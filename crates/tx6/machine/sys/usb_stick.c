/* A USB disk for the unit's port, bulk-only with the SCSI command set.

     disk FILE [locked] [empty] [each=US] [id=V:P] [full] [units=N] [cb|cbi] [set=N] [uas]

   FILE is an image of whole sectors of 512 bytes; what the unit writes goes
   into it.  `locked` protects it, `empty` starts without the medium, `each`
   is how long a command that reads or writes takes, in microseconds.
   `usb device disk out` and `disk in` take the medium away and put it back,
   `disk fail N` makes the next N reads or writes fail, `disk busy MS` makes
   the next read or write take so long.  A command that fails, or has less
   to send than was asked for, halts the endpoint as real disks do.
   `units=N`: a card reader whose last slot has the medium.  `cb` and `cbi`
   are the two older ways to carry commands, in a control request, without
   and with an interrupt at the end; `set=N` is the subclass (6), 4 a floppy
   drive.  `uas`: a second setting of the interface, as newer disks have it.
   `disk odd WHAT [N]` spoils the end of the next N commands: `tag`, `mark`
   and `phase` are wrong bytes of the status, `halt` a halt in its place,
   `short` a status too short, `less` half of the data, `block` a command
   that is refused as such.  */
#include "usb_device.h"

enum { SECTOR = 512, IN = 1, OUT = 2, INTERRUPT = 3, FLOPPY = 4 };
enum stage { COMMAND, SENDS, TAKES, STATUS };
enum { CBI = 0, CB = 1, BULK_ONLY = 0x50 };

static const char *const oddities[] = { "tag", "mark", "phase", "halt", "short", "less", "block" };
enum { TAG, MARK, PHASE, HALT, SHORT, LESS, BLOCK, ODDITIES };

struct stick
{
  FILE *f;
  uint32_t sectors;
  int locked, medium, changed, fail, busy, each;
  int units, set, protocol, unit;       /* unit: which one the command is for */
  int odd, odd_left;
  enum stage stage;
  uint8_t tag[4], sense[3];
  int failed;
  uint32_t residue;
  uint8_t *data;                /* what a command sends or takes */
  uint32_t len, at, lba, wanted;
  uint64_t ready;               /* not before then */
  ev_t ev;
  uint64_t reads, writes;       /* sectors */
};

static int
make (struct device *d, int argc, char **argv)
{
  struct stick *s = calloc (1, sizeof *s);
  const int size = d->full ? 64 : 512;
  const char *units = device_word (argc, argv, "units"), *set = device_word (argc, argv, "set");
  int vendor = 0x1209, product = 0x0003;
  d->own = s;
  if (argc < 1 || !device_number_pair (device_word (argc, argv, "id"), &vendor, &product))
    return 0;
  s->locked = device_has (argc, argv, "locked");
  s->medium = !device_has (argc, argv, "empty");
  s->each = device_word (argc, argv, "each") ? atoi (device_word (argc, argv, "each")) : 0;
  s->changed = 1;
  s->f = host_open (argv[0], s->locked ? "rb" : "r+b");
  if (!s->f)
    {
      sim_print ("cannot open %s\n", argv[0]);
      return 0;
    }
  host_seek (s->f, 0, SEEK_END);
  s->sectors = (uint32_t)(host_tell (s->f) / SECTOR);
  s->data = malloc (16u << 20);
  device_is (d, vendor, product, 0, "Bench", "Stick", "0001");
  device_config (d, 1, 100);
  s->protocol = device_has (argc, argv, "cb") ? CB : device_has (argc, argv, "cbi") ? CBI : BULK_ONLY;
  s->units = units ? atoi (units) : 1;
  s->set = set ? atoi (set) : 6;
  if (s->units < 1 || s->units > 8 || s->set < 1 || s->set > 6)
    return 0;
  device_add (d, (const uint8_t[]){ 9, 4, 0, 0, s->protocol == CBI ? 3 : 2, 8, (uint8_t)s->set, (uint8_t)s->protocol, 0 }, 9);
  device_add (d, (const uint8_t[]){ 7, 5, 0x80 | IN, 2, (uint8_t)size, (uint8_t)(size >> 8), 0,
                                    7, 5, OUT, 2, (uint8_t)size, (uint8_t)(size >> 8), 0 }, 14);
  if (s->protocol == CBI)
    device_add (d, (const uint8_t[]){ 7, 5, 0x80 | INTERRUPT, 3, 2, 0, 10 }, 7);
  if (device_has (argc, argv, "uas"))
    {
      static const uint8_t ends[4] = { 0x04, 0x85, 0x86, 0x07 };
      int i;
      device_add (d, (const uint8_t[]){ 9, 4, 0, 1, 4, 8, 6, 0x62, 0 }, 9);
      for (i = 0; i < 4; i++)
        device_add (d, (const uint8_t[]){ 7, 5, ends[i], 2, (uint8_t)size, (uint8_t)(size >> 8), 0, 4, 0x24, (uint8_t)(i + 1), 0 },
                    11);
    }
  return 1;
}

static uint32_t
be (const uint8_t *p, int n)
{
  uint32_t v = 0;
  for (; n; n--)
    v = v << 8 | *p++;
  return v;
}

static void
put_be (uint8_t *p, uint32_t v)
{
  p[0] = (uint8_t)(v >> 24), p[1] = (uint8_t)(v >> 16), p[2] = (uint8_t)(v >> 8), p[3] = (uint8_t)v;
}

static int
fails (struct stick *s, int key, int code, int more)
{
  s->sense[0] = (uint8_t)key, s->sense[1] = (uint8_t)code, s->sense[2] = (uint8_t)more;
  return -1;
}

/* Whether there is something to read; the first command after a change says so.  */
static int
medium (struct stick *s)
{
  if (!s->medium || s->unit != s->units - 1)
    return fails (s, 2, 0x3a, 0);
  if (s->changed)
    {
      s->changed = 0;
      return fails (s, 6, 0x28, 0);
    }
  return 0;
}

static void
again (bfsim_t *sd, void *arg)
{
  usb_device_changed (sd);
}

static int
transfer (struct device *d, const uint8_t *c, int writes)
{
  struct stick *s = d->own;
  const uint32_t lba = be (c + 2, 4), n = be (c + 7, 2) * SECTOR;
  if (medium (s))
    return -1;
  if (lba + n / SECTOR > s->sectors)
    return fails (s, 5, 0x21, 0);
  if (writes && s->locked)
    return fails (s, 7, 0x27, 0);
  if (s->fail)
    {
      s->fail--;
      return fails (s, 3, writes ? 0x03 : 0x11, 0);
    }
  s->lba = lba;
  if (s->busy || s->each)
    {
      const uint64_t time = s->busy ? MS (s->busy) : US (s->each);
      s->ready = d->sd->cycles + time;
      s->ev.fn = again;
      s->ev.name = "usb disk busy";
      sched_in (d->sd, &s->ev, time);
      s->busy = 0;
    }
  if (writes)
    {
      s->writes += n / SECTOR;
      return 0;
    }
  s->reads += n / SECTOR;
  host_seek (s->f, (int64_t)lba * SECTOR, SEEK_SET);
  return (int)fread (s->data, 1, n, s->f);
}

/* The bytes that a command gives, below 0 when it fails.  */
static int
command (struct device *d, const uint8_t *c)
{
  static const uint8_t inquiry[36] = "\0\x80\4\2\x1f\0\0\0" "Bench   " "Stick           " "1.0 ";
  struct stick *s = d->own;
  uint8_t *b = s->data;
  switch (c[0])
    {
    case 0x00:
      return medium (s);
    case 0x03:
      memset (b, 0, 18);
      b[0] = 0x70, b[2] = s->sense[0], b[7] = 10, b[12] = s->sense[1], b[13] = s->sense[2];
      memset (s->sense, 0, 3);
      return c[4] < 18 ? c[4] : 18;
    case 0x12:
      if (c[1] & 1)
        return fails (s, 5, 0x24, 0);
      memcpy (b, inquiry, 36);
      return c[4] < 36 ? c[4] : 36;
    case 0x1a: case 0x5a:
      memset (b, 0, 8);
      b[0] = c[0] == 0x1a ? 3 : 0;
      b[1] = c[0] == 0x1a ? 0 : 6;
      b[c[0] == 0x1a ? 2 : 3] = s->locked ? 0x80 : 0;
      return c[0] == 0x1a ? 4 : 8;
    case 0x1b: case 0x1e: case 0x35:
      return 0;
    case 0x23:
      memset (b, 0, 12);
      b[3] = 8;
      put_be (b + 4, s->sectors);
      put_be (b + 8, SECTOR);
      b[8] = s->medium ? 2 : 3;
      return 12;
    case 0x25:
      if (medium (s))
        return -1;
      put_be (b, s->sectors - 1);
      put_be (b + 4, SECTOR);
      return 8;
    case 0x28:
      return transfer (d, c, 0);
    case 0x2a:
      return transfer (d, c, 1);
    }
  return fails (s, 5, 0x20, 0);
}

/* Whether this is one of the commands that a script has spoiled so.  */
static int
spoiled (struct stick *s, int how)
{
  if (!s->odd_left || s->odd != how)
    return 0;
  s->odd_left--;
  return 1;
}

static int
run_command (struct device *d, const uint8_t *c, int len)
{
  struct stick *s = d->own;
  char head[32];
  int r;
  s->at = 0;
  s->unit = c[1] >> 5;
  r = command (d, c);
  s->failed = r < 0;
  if (r < 0)
    snprintf (head, sizeof head, "scsi fails %x/%02x", s->sense[0], s->sense[1]);
  else
    snprintf (head, sizeof head, "scsi");
  device_say_hex (d, head, c, len);
  if (r > 0 && spoiled (s, LESS))
    r /= 2;
  return r;
}

/* A command in a control request says nothing of its data: the device knows how much it is.  */
static int
command_request (struct device *d, const uint8_t *c, int len)
{
  struct stick *s = d->own;
  const int writes = c[0] == 0x2a, r = spoiled (s, BLOCK) ? -1 : run_command (d, c, len);
  s->residue = 0;
  s->len = r < 0 ? 0 : writes ? be (c + 7, 2) * SECTOR : (uint32_t)r;
  s->stage = s->len ? writes ? TAKES : SENDS : STATUS;
  if (r < 0 && s->protocol == CB)
    return -1;
  if (r < 0 && c[0])
    *(writes ? &d->halt_out : &d->halt_in) |= writes ? 1u << OUT : 1u << IN;
  return 0;
}

static void
take_command (struct device *d, const struct usb_packet *p)
{
  struct stick *s = d->own;
  const uint8_t *b = p->data;
  int r, in = b[12] & 0x80;
  if (p->len != 31 || memcmp (b, "USBC", 4))
    {
      device_say (d, "disk: no command in a packet of %d bytes", p->len);
      d->halt_in |= 1u << IN;
      d->halt_out |= 1u << OUT;
      return;
    }
  memcpy (s->tag, b + 4, 4);
  s->wanted = b[8] | b[9] << 8 | b[10] << 16 | (uint32_t)b[11] << 24;
  r = run_command (d, b + 15, b[14] > 16 ? 16 : b[14]);
  if (!s->wanted)
    {
      s->residue = 0;
      s->stage = STATUS;
      return;
    }
  if (in)
    {
      s->len = r < 0 ? 0 : (uint32_t)r < s->wanted ? (uint32_t)r : s->wanted;
      s->residue = s->wanted - s->len;
      s->stage = SENDS;
      if (!s->len)
        {
          d->halt_in |= 1u << IN;
          s->stage = STATUS;
        }
      return;
    }
  s->len = s->wanted;
  s->residue = 0;
  s->stage = TAKES;
  if (r < 0)
    {
      d->halt_out |= 1u << OUT;
      s->residue = s->wanted;
      s->stage = STATUS;
    }
}

static enum usb_answer
out (struct device *d, int ep, const struct usb_packet *p)
{
  struct stick *s = d->own;
  if (ep != OUT || d->sd->cycles < s->ready)
    return USB_NAK;
  if (s->stage == COMMAND && s->protocol == BULK_ONLY)
    {
      if (spoiled (s, BLOCK))
        {
          d->halt_out |= 1u << OUT;
          s->failed = 1;
          s->stage = STATUS;
          return USB_STALL;
        }
      take_command (d, p);
      usb_device_changed (d->sd);
      return USB_ACK;
    }
  if (s->stage != TAKES)
    return USB_NAK;
  if (s->at + p->len <= s->len)
    memcpy (s->data + s->at, p->data, p->len);
  s->at += p->len;
  if (s->at >= s->len)
    {
      host_seek (s->f, (int64_t)s->lba * SECTOR, SEEK_SET);
      fwrite (s->data, 1, s->len, s->f);
      s->stage = STATUS;
      usb_device_changed (d->sd);
    }
  return USB_ACK;
}

static enum usb_answer
in (struct device *d, int ep, struct usb_packet *p)
{
  struct stick *s = d->own;
  const uint32_t size = d->high ? 512 : 64;
  if (ep == INTERRUPT && s->stage == STATUS)
    {
      p->data[0] = s->set == FLOPPY && s->failed ? s->sense[1] : 0;
      p->data[1] = s->set == FLOPPY ? s->failed ? s->sense[2] : 0 : (uint8_t)s->failed;
      if (spoiled (s, PHASE))
        p->data[1] = 2;
      p->len = 2;
      s->stage = COMMAND;
      return USB_ACK;
    }
  if (ep != IN || d->sd->cycles < s->ready)
    return USB_NAK;
  if (s->stage == SENDS)
    {
      p->len = s->len - s->at < size ? s->len - s->at : size;
      memcpy (p->data, s->data + s->at, p->len);
      s->at += p->len;
      if (s->at == s->len)
        {
          s->stage = STATUS;
          if (s->residue && !(s->len % size))
            d->halt_in |= 1u << IN;
        }
      return USB_ACK;
    }
  if (s->stage != STATUS || s->protocol != BULK_ONLY)
    return USB_NAK;
  if (spoiled (s, HALT))
    {
      d->halt_in |= 1u << IN;
      return USB_STALL;
    }
  memcpy (p->data, spoiled (s, MARK) ? "USBX" : "USBS", 4);
  memcpy (p->data + 4, s->tag, 4);
  p->data[8] = (uint8_t)s->residue, p->data[9] = (uint8_t)(s->residue >> 8);
  p->data[10] = (uint8_t)(s->residue >> 16), p->data[11] = (uint8_t)(s->residue >> 24);
  p->data[12] = spoiled (s, PHASE) ? 2 : (uint8_t)s->failed;
  p->data[4] ^= (uint8_t)spoiled (s, TAG);
  p->len = spoiled (s, SHORT) ? 12 : 13;
  s->stage = COMMAND;
  return USB_ACK;
}

static int
control (struct device *d, const uint8_t r[8], uint8_t *b, int len)
{
  struct stick *s = d->own;
  if (r[0] == 0xa1 && r[1] == 0xfe && s->protocol == BULK_ONLY)
    return b[0] = (uint8_t)(s->units - 1), 1;
  if (r[0] == 0x21 && r[1] == 0xff)
    return s->stage = COMMAND, 0;
  if (r[0] == 0x21 && !r[1] && s->protocol != BULK_ONLY && len >= 6)
    return command_request (d, b, len);
  return -1;
}

static void
reset (struct device *d)
{
  ((struct stick *)d->own)->stage = COMMAND;
}

static int
oddity (const char *name)
{
  int i;
  for (i = 0; i < ODDITIES && strcmp (oddities[i], name); i++)
    ;
  return i;
}

static int
check (int argc, char **argv)
{
  if (argc < 2 || strcmp (argv[0], "disk"))
    return 0;
  if (!strcmp (argv[1], "in") || !strcmp (argv[1], "out") || !strcmp (argv[1], "say"))
    return argc == 2;
  if (!strcmp (argv[1], "odd"))
    return (argc == 3 || (argc == 4 && atoi (argv[3]) > 0)) && oddity (argv[2]) < ODDITIES;
  return (!strcmp (argv[1], "fail") || !strcmp (argv[1], "busy")) && argc == 3 && atoi (argv[2]) > 0;
}

static void
request (struct device *d, int argc, char **argv)
{
  struct stick *s = d->own;
  if (!strcmp (argv[1], "say"))
    device_say (d, "disk %llu sectors read, %llu written", (unsigned long long)s->reads, (unsigned long long)s->writes);
  else if (!strcmp (argv[1], "fail"))
    s->fail = atoi (argv[2]);
  else if (!strcmp (argv[1], "busy"))
    s->busy = atoi (argv[2]);
  else if (!strcmp (argv[1], "odd"))
    {
      s->odd = oddity (argv[2]);
      s->odd_left = argc > 3 ? atoi (argv[3]) : 1;
    }
  else
    {
      s->medium = argv[1][0] == 'i';
      s->changed = 1;
      device_say (d, "the medium is %s", argv[1]);
    }
}

static void
gone (struct device *d)
{
  struct stick *s = d->own;
  sched_cancel (d->sd, &s->ev);
  if (s->f)
    fclose (s->f);
  free (s->data);
}

const struct kind kind_disk = {
  .name = "disk", .make = make, .check = check, .request = request, .reset = reset, .control = control, .in = in, .out = out,
  .gone = gone
};
