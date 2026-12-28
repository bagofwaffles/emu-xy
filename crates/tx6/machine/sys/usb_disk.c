/* The host's side of a mass storage device: bulk-only transport, the SCSI
   commands that computers send, and the FAT12 or FAT16 volume on the disk, so
   that a script can list, fetch and put files and eject the disk as a person
   does.  Runs in the thread of usb_host.c.  */
#include "usb.h"
#include <ctype.h>
#include <strings.h>

enum { SECTOR = 512, TIMEOUT_MS = 20000, ASK_MS = 1000 };

static struct disk
{
  int interface, in, out;
  uint32_t tag;
  uint32_t sectors;
  int ready;                    /* the medium is there */
  uint64_t asked;
} d;

/* ---- bulk-only transport ---- */

static void
put32 (uint8_t *p, uint32_t v)
{
  p[0] = (uint8_t)v;
  p[1] = (uint8_t)(v >> 8);
  p[2] = (uint8_t)(v >> 16);
  p[3] = (uint8_t)(v >> 24);
}

static void
put32_be (uint8_t *p, uint32_t v)
{
  p[0] = (uint8_t)(v >> 24);
  p[1] = (uint8_t)(v >> 16);
  p[2] = (uint8_t)(v >> 8);
  p[3] = (uint8_t)v;
}

static uint32_t
get32_be (const uint8_t *p)
{
  return (uint32_t)p[0] << 24 | p[1] << 16 | p[2] << 8 | p[3];
}

static uint32_t
get32 (const uint8_t *p)
{
  return (uint32_t)p[3] << 24 | p[2] << 16 | p[1] << 8 | p[0];
}

static int
get16 (const uint8_t *p)
{
  return p[0] | p[1] << 8;
}

/* Everything back to the start, after an answer that makes no sense.  */
static void
transport_reset (void)
{
  const uint8_t s[8] = { 0x21, 0xff, 0, 0, (uint8_t)d.interface, 0, 0, 0 };
  usb_say ("disk transport reset");
  usb_control (s, NULL);
  usb_clear_halt (0x80 | d.in);
  usb_clear_halt (d.out);
}

/* A command with its data; *moved gets the bytes of the data stage.  Returns
   the status byte (0 good, 1 failed) or a USB error.  */
static int
command (const uint8_t *cdb, int cdb_len, int in, uint8_t *data, int len, int *moved)
{
  uint8_t cbw[31] = { 'U', 'S', 'B', 'C' }, csw[13];
  int r, n = 0;
  put32 (cbw + 4, ++d.tag);
  put32 (cbw + 8, (uint32_t)len);
  cbw[12] = in && len ? 0x80 : 0;
  cbw[14] = (uint8_t)cdb_len;
  memcpy (cbw + 15, cdb, cdb_len);
  r = usb_bulk_out (d.out, cbw, 31, TIMEOUT_MS);
  if (r >= 0 && len)
    {
      r = in ? usb_bulk_in (d.in, data, len, TIMEOUT_MS) : usb_bulk_out (d.out, data, len, TIMEOUT_MS);
      if (r == USB_STALLED)
        r = usb_clear_halt (in ? 0x80 | d.in : d.out);
      else
        n = r;
    }
  if (moved)
    *moved = n > 0 ? n : 0;
  if (r >= 0)
    {
      r = usb_bulk_in (d.in, csw, 13, TIMEOUT_MS);
      if (r == USB_STALLED)
        {
          usb_clear_halt (0x80 | d.in);
          r = usb_bulk_in (d.in, csw, 13, TIMEOUT_MS);
        }
    }
  if (r == USB_GONE)
    return r;
  if (r != 13 || memcmp (csw, "USBS", 4) || get32 (csw + 4) != d.tag || csw[12] > 1)
    {
      transport_reset ();
      return USB_TIMEOUT;
    }
  return csw[12];
}

/* ---- the commands ---- */

/* The reason of the last failure: key, code, qualifier.  */
static uint32_t
sense (void)
{
  const uint8_t c[6] = { 0x03, 0, 0, 0, 18, 0 };
  uint8_t s[18] = { 0 };
  int n;
  if (command (c, 6, 1, s, 18, &n) || n < 14)
    return 0;
  return (uint32_t)(s[2] & 0xf) << 16 | s[12] << 8 | s[13];
}

static int
unit_ready (void)
{
  const uint8_t c[6] = { 0 };
  return command (c, 6, 1, NULL, 0, NULL);
}

static int
sectors_move (int write, uint32_t lba, int count, uint8_t *b)
{
  int r, n;
  while (count)
    {
      const int now = count < 128 ? count : 128;
      uint8_t c[10] = { write ? 0x2a : 0x28 };
      put32_be (c + 2, lba);
      c[8] = (uint8_t)now;
      r = command (c, 10, !write, b, now * SECTOR, &n);
      if (r || n != now * SECTOR)
        {
          usb_say ("disk %s of %d at %u failed: %d, %d bytes, sense %06x", write ? "write" : "read", now, lba, r, n,
                   r == 1 ? sense () : 0);
          return -1;
        }
      lba += now;
      count -= now;
      b += now * SECTOR;
    }
  return 0;
}

static int
capacity (void)
{
  const uint8_t c[10] = { 0x25 };
  uint8_t b[8];
  int n;
  if (command (c, 10, 1, b, 8, &n) || n != 8)
    return -1;
  usb_say_hex ("disk capacity", b, 8);
  d.sectors = get32_be (b) + 1;
  return get32_be (b + 4) == SECTOR ? 0 : -1;
}

/* Whether the medium is there; says so when that has changed.  */
static int
look (void)
{
  int r = unit_ready ();
  uint32_t why = r == 1 ? sense () : 0;
  d.asked = 0;
  if (why == 0x062800)          /* a new medium: said once */
    r = unit_ready ();
  if (r == 0 && !d.ready)
    {
      usb_say ("disk medium in");
      d.ready = capacity () == 0;
    }
  else if (r == 1 && d.ready)
    {
      usb_say ("disk medium out, sense %06x", why);
      d.ready = 0;
    }
  return d.ready;
}

void
disk_start (int interface, int in, int out)
{
  static const uint8_t inquiry[6] = { 0x12, 0, 0, 0, 36, 0 };
  static const uint8_t formats[10] = { 0x23, 0, 0, 0, 0, 0, 0, 0, 252, 0 };
  static const uint8_t mode[6] = { 0x1a, 0, 0x3f, 0, 192, 0 };
  const uint8_t max_lun[8] = { 0xa1, 0xfe, 0, 0, (uint8_t)interface, 0, 1, 0 };
  uint8_t b[256];
  int n, r;
  memset (&d, 0, sizeof d);
  d.interface = interface;
  d.in = in;
  d.out = out;
  n = usb_control (max_lun, b);
  if (n == 1)
    usb_say ("disk units %d", b[0] + 1);
  else
    usb_say ("disk units: refused");
  r = command (inquiry, 6, 1, b, 36, &n);
  if (r < 0)
    return;
  usb_say_hex ("disk inquiry", b, n);
  r = command (formats, 10, 1, b, 252, &n);
  if (r < 0)
    return;
  usb_say_hex (r ? "disk formats refused" : "disk formats", b, r ? 0 : n);
  if (r)
    sense ();
  look ();
  r = command (mode, 6, 1, b, 192, &n);
  if (r >= 0)
    usb_say_hex (r ? "disk mode refused" : "disk mode", b, r ? 0 : n);
  if (r == 1)
    sense ();
}

/* As a computer does all the time while a disk is connected.  */
void
disk_idle (void)
{
  if (d.asked && usb_now () - d.asked < MS (ASK_MS))
    return;
  look ();
  d.asked = usb_now ();
}

static void
eject (void)
{
  static const uint8_t allow[6] = { 0x1e }, flush[10] = { 0x35 }, stop[6] = { 0x1b, 0, 0, 0, 2, 0 };
  int a = command (allow, 6, 1, NULL, 0, NULL), f, s;
  if (a == 1)
    sense ();
  f = command (flush, 10, 1, NULL, 0, NULL);
  if (f == 1)
    sense ();
  s = command (stop, 6, 1, NULL, 0, NULL);
  if (s == 1)
    sense ();
  usb_say ("disk ejected: allow removal %d, flush %d, stop %d", a, f, s);
}

/* ---- the volume ---- */

struct volume
{
  uint32_t start, fat, root, data;      /* sectors */
  int fats, fat_sectors, root_entries, cluster, clusters, bits;
  uint8_t *table;                       /* the first FAT */
};

static int
volume_open (struct volume *v)
{
  uint8_t b[SECTOR];
  uint32_t total;
  memset (v, 0, sizeof *v);
  if (sectors_move (0, 0, 1, b))
    return -1;
  if (b[0] != 0xeb && b[0] != 0xe9)
    {
      v->start = get32 (b + 0x1c6);     /* the first partition */
      if (sectors_move (0, v->start, 1, b))
        return -1;
    }
  v->fats = b[16];
  v->fat_sectors = get16 (b + 22);
  v->root_entries = get16 (b + 17);
  v->cluster = b[13];
  total = get16 (b + 19) ? (uint32_t)get16 (b + 19) : get32 (b + 32);
  if (get16 (b + 11) != SECTOR || !v->cluster || !v->fats || !v->fat_sectors || !v->root_entries
      || b[510] != 0x55 || b[511] != 0xaa)
    {
      usb_say ("disk holds no FAT volume");
      return -1;
    }
  v->fat = v->start + get16 (b + 14);
  v->root = v->fat + v->fats * v->fat_sectors;
  v->data = v->root + (v->root_entries * 32 + SECTOR - 1) / SECTOR;
  v->clusters = (int)((v->start + total - v->data) / v->cluster);
  v->bits = v->clusters < 4085 ? 12 : 16;
  v->table = malloc (v->fat_sectors * SECTOR);
  return sectors_move (0, v->fat, v->fat_sectors, v->table);
}

static int
fat_get (const struct volume *v, int c)
{
  int x;
  if (v->bits == 16)
    return get16 (v->table + 2 * c);
  x = get16 (v->table + c + c / 2);
  return c & 1 ? x >> 4 : x & 0xfff;
}

static void
fat_set (struct volume *v, int c, int next)
{
  uint8_t *p = v->table + (v->bits == 16 ? 2 * c : c + c / 2);
  int x = next;
  if (v->bits == 12)
    x = c & 1 ? (get16 (p) & 0xf) | (next & 0xfff) << 4 : (get16 (p) & 0xf000) | (next & 0xfff);
  p[0] = (uint8_t)x;
  p[1] = (uint8_t)(x >> 8);
}

static int
fat_end (const struct volume *v, int c)
{
  return c < 2 || c >= (v->bits == 16 ? 0xfff8 : 0xff8);
}

static uint32_t
cluster_at (const struct volume *v, int c)
{
  return v->data + (uint32_t)(c - 2) * v->cluster;
}

/* The bytes of a chain of clusters; *len comes back as what there is.  */
static uint8_t *
chain_read (const struct volume *v, int first, int *len)
{
  const int size = v->cluster * SECTOR;
  uint8_t *b = NULL;
  int n = 0, c;
  for (c = first; !fat_end (v, c) && n < v->clusters; c = fat_get (v, c), n++)
    {
      b = realloc (b, (n + 1) * size);
      if (sectors_move (0, cluster_at (v, c), v->cluster, b + n * size))
        {
          free (b);
          return NULL;
        }
    }
  *len = n * size;
  return b ? b : malloc (1);
}

struct entry { char name[256]; int directory, first; uint32_t size, stamp; };

static void
short_name (const uint8_t *e, char *out)
{
  int i;
  for (i = 0; i < 8 && e[i] != ' '; i++)
    *out++ = (char)(e[12] & 8 ? tolower (e[i]) : e[i]);
  if (e[8] != ' ')
    *out++ = '.';
  for (i = 8; i < 11 && e[i] != ' '; i++)
    *out++ = (char)(e[12] & 0x10 ? tolower (e[i]) : e[i]);
  *out = 0;
}

static const int long_at[13] = { 1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30 };

/* Calls back for every file and directory of a directory's bytes.  */
static void
directory_walk (const uint8_t *b, int len, void (*fn) (void *, const struct entry *), void *arg)
{
  char name[261] = "";
  int i, k;
  for (i = 0; i + 32 <= len && b[i]; i += 32)
    {
      const uint8_t *e = b + i;
      struct entry x;
      if (e[0] == 0xe5)
        continue;
      if (e[11] == 0x0f)
        {
          const int part = (e[0] & 0x1f) - 1;
          if (e[0] & 0x40)
            memset (name, 0, sizeof name);
          for (k = 0; k < 13 && part >= 0 && part < 20; k++)
            {
              const int c = get16 (e + long_at[k]);
              name[13 * part + k] = c == 0xffff ? 0 : c > 0x7e ? '?' : (char)c;
            }
          continue;
        }
      memset (&x, 0, sizeof x);
      if (name[0])
        snprintf (x.name, sizeof x.name, "%s", name);
      else
        short_name (e, x.name);
      name[0] = 0;
      if (e[11] & 0x08)
        {
          usb_say ("disk label \"%s\"", x.name);
          continue;
        }
      x.directory = (e[11] & 0x10) != 0;
      x.first = get16 (e + 26);
      x.size = get32 (e + 28);
      x.stamp = get32 (e + 22);
      if (x.name[0] != '.' || (x.name[1] && x.name[1] != '.'))
        fn (arg, &x);
    }
}

static uint8_t *
root_read (const struct volume *v, int *len)
{
  const int n = (int)(v->data - v->root);
  uint8_t *b = malloc (n * SECTOR);
  *len = n * SECTOR;
  if (sectors_move (0, v->root, n, b))
    {
      free (b);
      return NULL;
    }
  return b;
}

/* ---- list and get ---- */

struct walk
{
  const struct volume *v;
  char path[600];
  const char *want;             /* NULL: every file is said */
  struct entry found;
  int hit;
};

static void
visit (void *arg, const struct entry *e)
{
  struct walk *w = arg;
  const size_t kept = strlen (w->path);
  snprintf (w->path + kept, sizeof w->path - kept, "/%s", e->name);
  if (w->want && !strcasecmp (w->path + 1, w->want))
    {
      w->found = *e;
      w->hit = 1;
    }
  if (!w->want)
    usb_say ("disk file %s %s%u %04x-%04x", w->path + 1, e->directory ? "directory " : "", e->size, e->stamp >> 16,
             e->stamp & 0xffff);
  if (e->directory)
    {
      int len;
      uint8_t *b = chain_read (w->v, e->first, &len);
      if (b)
        directory_walk (b, len, visit, w);
      free (b);
    }
  w->path[kept] = 0;
}

static int
walk_volume (struct volume *v, struct walk *w)
{
  int len;
  uint8_t *b = root_read (v, &len);
  if (!b)
    return -1;
  w->v = v;
  directory_walk (b, len, visit, w);
  free (b);
  return 0;
}

static void
list (void)
{
  struct volume v;
  struct walk w = { 0 };
  int c, used = 0;
  if (!volume_open (&v))
    {
      for (c = 2; c < v.clusters + 2; c++)
        used += fat_get (&v, c) != 0;
      usb_say ("disk volume FAT%d, %d clusters of %d, %d used", v.bits, v.clusters, v.cluster * SECTOR, used);
      walk_volume (&v, &w);
    }
  free (v.table);
}

static int
save (const char *path, const uint8_t *b, int len)
{
  FILE *f = host_open (path, "wb");
  int good = f && (int)fwrite (b, 1, len, f) == len;
  if (f && fclose (f))
    good = 0;
  if (!good)
    usb_say ("cannot write %s", path);
  return good;
}

static void
get (const char *name, const char *to)
{
  struct volume v;
  struct walk w = { .want = name };
  uint8_t *b;
  int len;
  if (!volume_open (&v) && !walk_volume (&v, &w))
    {
      if (!w.hit)
        usb_say ("disk has no %s", name);
      else if ((b = chain_read (&v, w.found.first, &len)))
        {
          if (len < (int)w.found.size)
            usb_say ("disk file %s is cut: %d of %u bytes", name, len, w.found.size);
          else if (save (to, b, (int)w.found.size))
            usb_say ("disk got %s, %u bytes", name, w.found.size);
          free (b);
        }
    }
  free (v.table);
}

/* ---- put ---- */

static uint8_t *
load (const char *path, int *len)
{
  FILE *f = host_open (path, "rb");
  uint8_t *b;
  int64_t size;
  if (!f)
    return NULL;
  host_seek (f, 0, SEEK_END);
  size = host_tell (f);
  rewind (f);
  b = calloc (1, size + 0x10000);       /* room to fill the last cluster */
  *len = (int)fread (b, 1, size, f);
  fclose (f);
  return b;
}

/* The entries of a new file: its long name in pieces, last piece first, then
   the entry itself under a made-up short name.  Returns how many.  */
static int
new_entries (uint8_t *out, const char *name, int serial, int first, uint32_t size)
{
  const int pieces = ((int)strlen (name) + 12) / 13;
  const char *dot = strrchr (name, '.');
  uint8_t *e = out + 32 * pieces, sum = 0;
  char base[9];
  int i, k;
  memset (out, 0, 32 * (pieces + 1));
  snprintf (base, sizeof base, "FILE~%d", serial % 100);
  memset (e, ' ', 11);
  memcpy (e, base, strlen (base));
  for (i = 0; dot && i < 3 && dot[1 + i]; i++)
    e[8 + i] = (uint8_t)toupper ((unsigned char)dot[1 + i]);
  e[11] = 0x20;
  put32 (e + 22, 0x5b996000);           /* 25 December 2025, 12:00 */
  e[26] = (uint8_t)first;
  e[27] = (uint8_t)(first >> 8);
  put32 (e + 28, size);
  for (i = 0; i < 11; i++)
    sum = (uint8_t)((sum << 7 | sum >> 1) + e[i]);
  for (i = 0; i < pieces; i++)
    {
      uint8_t *p = out + 32 * (pieces - 1 - i);
      int over = 0;
      p[0] = (uint8_t)((i + 1) | (i == pieces - 1 ? 0x40 : 0));
      p[11] = 0x0f;
      p[13] = sum;
      for (k = 0; k < 13; k++)
        {
          const int at = 13 * i + k, c = over ? 0xffff : (unsigned char)name[at];
          if (!c)
            over = 1;
          p[long_at[k]] = (uint8_t)c;
          p[long_at[k] + 1] = (uint8_t)(c >> 8);
        }
    }
  return pieces + 1;
}

/* The place of count free entries in a row, or -1.  */
static int
free_entries (const uint8_t *root, int len, int count)
{
  int i, run = 0;
  for (i = 0; i + 32 <= len; i += 32)
    {
      run = root[i] == 0 || root[i] == 0xe5 ? run + 1 : 0;
      if (run == count)
        return i / 32 - count + 1;
    }
  return -1;
}

static int
put_file (struct volume *v, const char *name, uint8_t *b, int len)
{
  const int size = v->cluster * SECTOR, need = (len + size - 1) / size;
  uint8_t entries[32 * 21], *root;
  int first = 0, last = 0, done = 0, c, i, count, at, root_len, ok;
  for (c = 2; c < v->clusters + 2 && done < need; c++)
    {
      if (fat_get (v, c))
        continue;
      if (sectors_move (1, cluster_at (v, c), v->cluster, b + done * size))
        return -1;
      if (last)
        fat_set (v, last, c);
      else
        first = c;
      fat_set (v, c, 0xffff);
      last = c;
      done++;
    }
  if (done < need)
    {
      usb_say ("disk is full");
      return -1;
    }
  root = root_read (v, &root_len);
  if (!root)
    return -1;
  count = new_entries (entries, name, first + 1, first, (uint32_t)len);
  at = free_entries (root, root_len, count);
  ok = at >= 0;
  for (i = 0; i < v->fats && ok; i++)
    ok = !sectors_move (1, v->fat + i * v->fat_sectors, v->fat_sectors, v->table);
  if (ok)
    {
      memcpy (root + 32 * at, entries, 32 * count);
      ok = !sectors_move (1, v->root, root_len / SECTOR, root);
    }
  free (root);
  return ok ? 0 : -1;
}

static void
put (const char *from, const char *name)
{
  struct volume v;
  int len;
  uint8_t *b = load (from, &len);
  if (!name)
    name = strrchr (from, '/') ? strrchr (from, '/') + 1 : from;
  if (!b)
    {
      usb_say ("cannot read %s", from);
      return;
    }
  if (!volume_open (&v))
    usb_say (put_file (&v, name, b, len) ? "disk put %s failed" : "disk put %s, %d bytes", name, len);
  free (v.table);
  free (b);
}

/* ---- plain sectors ---- */

static void
read_sectors (uint32_t lba, int count, const char *to)
{
  uint8_t *b = malloc ((size_t)count * SECTOR);
  if (!sectors_move (0, lba, count, b) && save (to, b, count * SECTOR))
    usb_say ("disk read %d at %u", count, lba);
  free (b);
}

static void
write_sectors (uint32_t lba, const char *from)
{
  int len;
  uint8_t *b = load (from, &len);
  if (!b)
    usb_say ("cannot read %s", from);
  else if (!sectors_move (1, lba, (len + SECTOR - 1) / SECTOR, b))
    usb_say ("disk wrote %d at %u", (len + SECTOR - 1) / SECTOR, lba);
  free (b);
}

/* ---- the requests of the script ---- */

int
disk_check (int argc, char **argv)
{
  if (argc < 1)
    return 0;
  if (!strcmp (argv[0], "list") || !strcmp (argv[0], "eject"))
    return argc == 1;
  if (!strcmp (argv[0], "wait"))
    return argc <= 2;
  if (!strcmp (argv[0], "get"))
    return argc == 3;
  if (!strcmp (argv[0], "put"))
    return argc == 2 || (argc == 3 && strlen (argv[2]) < 200);
  if (!strcmp (argv[0], "read"))
    return argc == 4 && isdigit ((unsigned char)argv[1][0]) && atoi (argv[2]) > 0;
  if (!strcmp (argv[0], "write"))
    return argc == 3 && isdigit ((unsigned char)argv[1][0]);
  return 0;
}

void
disk_request (int argc, char **argv)
{
  int ms = argc > 1 && !strcmp (argv[0], "wait") ? atoi (argv[1]) : 10000;
  if (!usb_has_disk ())
    {
      usb_say ("disk %s: the device is none", argv[0]);
      return;
    }
  /* a person waits until the disk is there; "wait" makes that longer */
  for (; !look () && ms > 0; ms -= 100)
    usb_sleep (MS (100));
  if (!d.ready)
    usb_say ("disk %s: no medium", argv[0]);
  else if (!strcmp (argv[0], "list"))
    list ();
  else if (!strcmp (argv[0], "eject"))
    eject ();
  else if (!strcmp (argv[0], "get"))
    get (argv[1], argv[2]);
  else if (!strcmp (argv[0], "put"))
    put (argv[1], argc == 3 ? argv[2] : NULL);
  else if (!strcmp (argv[0], "read"))
    read_sectors ((uint32_t)strtoull (argv[1], NULL, 0), atoi (argv[2]), argv[3]);
  else if (!strcmp (argv[0], "write"))
    write_sectors ((uint32_t)strtoull (argv[1], NULL, 0), argv[2]);
}
