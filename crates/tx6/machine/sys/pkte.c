/* PKTE0 (0x200E0000): the security packet engine (hardware reference, chapter
   15) with one of its algorithms, AES-256-CBC decryption (FIPS-197).  Two ways
   of giving it work:

   - autonomous ring mode: descriptors, keys and data in memory, one
     operation for each descriptor counted into CDSC;
   - direct host mode: key, IV and command in the registers, the packet word
     by word through the data buffer, up to 256 bytes each way.

   A unit ends every decryption with the pad error, having no pad to check,
   and does not write the IV back to the state record; so does this.  The
   time is that of a unit in ring mode, about 42 MiB/s.  */
#include "sim.h"
#include "aes.h"

#define CFG_RSTPE (1u << 0)
#define CFG_RSTRING (1u << 1)
#define CFG_MODE(c) (((c) >> 8) & 3)
enum { DIRECT = 0, RING = 3 };

#define CTL_HOSTRDY (1u << 0)
#define CTL_PERDY (1u << 1)
#define STATUS_PAD 0x02u
#define STATUS_COMMAND 0x80u          /* "extended error": a command that is not modelled */

#define LEN_MASK 0xfffffu
#define BUF_WORDS 64u

enum
{
  R_CTL = 0x00, R_LEN = 0x1c, R_CDRBASE = 0x80, R_RDRBASE = 0x84, R_RING_CFG = 0x88,
  R_CDSC = 0x90, R_RDSC = 0x94, R_CFG = 0x100, R_STAT = 0x104, R_INBUF = 0x110,
  R_OUTBUF = 0x114, R_CLK = 0x1e8, R_SA_CMD0 = 0x400, R_SA_CMD1 = 0x404, R_SA_KEY = 0x408,
  R_SA_RDY = 0x47c, R_STATE_IV = 0x500, R_DATA = 0x800
};

struct pkte
{
  bfsim_t *sd;
  uint32_t regs[0x800 / 4];
  uint32_t in[BUF_WORDS], out[BUF_WORDS];
  unsigned n_in, n_out, out_at, valid;  /* words; valid: bytes the host counted in */
  int ready, done;                      /* direct mode: the records are complete; the result is there */
  unsigned waiting, next;               /* ring mode: descriptors to do, the next one's place */
  unsigned results;
  ev_t ev;
};

/* ---- AES, decryption only ---- */

struct aes { uint8_t round[15][16]; };

static void
aes_key (struct aes *a, const uint8_t key[32])
{
  uint8_t *w = a->round[0], rcon = 1;
  int i, j;
  memcpy (w, key, 32);
  for (i = 8; i < 60; i++)
    {
      uint8_t t[4];
      memcpy (t, w + 4 * (i - 1), 4);
      if (i % 8 == 0)
        {
          uint8_t first = t[0];
          t[0] = (uint8_t)(aes_box[t[1]] ^ rcon);
          t[1] = aes_box[t[2]];
          t[2] = aes_box[t[3]];
          t[3] = aes_box[first];
          rcon = aes_times (rcon, 2);
        }
      else if (i % 8 == 4)
        for (j = 0; j < 4; j++)
          t[j] = aes_box[t[j]];
      for (j = 0; j < 4; j++)
        w[4 * i + j] = (uint8_t)(w[4 * (i - 8) + j] ^ t[j]);
    }
}

static void
aes_decrypt (const struct aes *a, const uint8_t in[16], uint8_t out[16])
{
  uint8_t s[16], t[16];
  int r, i, c;
  for (i = 0; i < 16; i++)
    s[i] = in[i] ^ a->round[14][i];
  for (r = 13; r >= 0; r--)
    {
      for (i = 0; i < 16; i++)          /* the rows go right by their number */
        t[(i + 4 * (i % 4)) % 16] = aes_box_back[s[i]];
      for (i = 0; i < 16; i++)
        t[i] ^= a->round[r][i];
      if (r == 0)
        break;
      for (c = 0; c < 16; c += 4)
        for (i = 0; i < 4; i++)
          s[c + i] = aes_times (t[c + i], 14) ^ aes_times (t[c + (i + 1) % 4], 11)
                     ^ aes_times (t[c + (i + 2) % 4], 13) ^ aes_times (t[c + (i + 3) % 4], 9);
    }
  memcpy (out, t, 16);
}

/* ---- an operation ---- */

static int
is_decryption (uint32_t cmd0, uint32_t cmd1)
{
  /* opcode, group and direction; AES, no hash; a key of 256 bits, CBC */
  return (cmd0 & 0x3f) == 0x08 && (cmd0 >> 8 & 0xf) == 3 && (cmd0 >> 12 & 0xf) == 0xf
         && (cmd1 >> 24 & 7) == 4 && (cmd1 >> 8 & 3) == 1;
}

static void
words_to_bytes (uint8_t *b, const uint32_t *w, int n)
{
  int i;
  for (i = 0; i < 4 * n; i++)
    b[i] = (uint8_t)(w[i / 4] >> 8 * (i % 4));
}

/* One block after the other; iv goes along.  */
static void
decrypt (const struct aes *a, uint8_t iv[16], const uint8_t *in, uint8_t *out)
{
  uint8_t kept[16];
  int i;
  memcpy (kept, in, 16);
  aes_decrypt (a, in, out);
  for (i = 0; i < 16; i++)
    out[i] ^= iv[i];
  memcpy (iv, kept, 16);
}

static uint64_t
duration (uint32_t len)
{
  return NS (200 + (uint64_t)len * 1000 / 44);
}

/* ---- ring mode ---- */

static uint32_t
ring_run (struct pkte *p, const uint32_t cd[8])
{
  bfsim_t *sd = p->sd;
  uint32_t sa[10], state[4], len = cd[7] & LEN_MASK, at;
  uint8_t key[32], iv[16];
  struct aes a;
  int i;
  for (i = 0; i < 10; i++)
    sa[i] = bus_read (sd, cd[3] + 4u * i, 4);
  for (i = 0; i < 4; i++)
    state[i] = bus_read (sd, cd[4] + 4u * i, 4);
  if (!is_decryption (sa[0], sa[1]) || len % 16)
    {
      sim_log (sd, "pkte: command %08x %08x with %u bytes is not modelled", sa[0], sa[1], len);
      return STATUS_COMMAND;
    }
  words_to_bytes (key, sa + 2, 8);
  words_to_bytes (iv, state, 4);
  aes_key (&a, key);
  for (at = 0; at < len; at += 16)
    {
      uint8_t in[16], out[16];
      for (i = 0; i < 16; i++)
        in[i] = (uint8_t)bus_read (sd, cd[1] + at + i, 1);
      decrypt (&a, iv, in, out);
      bus_write_block (sd, cd[2] + at, out, 16);
    }
  return STATUS_PAD;
}

static void
ring_fetch (struct pkte *p, uint32_t cd[8])
{
  int i;
  for (i = 0; i < 8; i++)
    cd[i] = bus_read (p->sd, p->regs[R_CDRBASE / 4] + 32u * p->next + 4u * i, 4);
}

static void
ring_start (struct pkte *p)
{
  uint32_t cd[8];
  if (p->ev.armed || !p->waiting)
    return;
  ring_fetch (p, cd);
  sched_in (p->sd, &p->ev, duration (cd[7] & LEN_MASK));
}

static void
ring_done (struct pkte *p)
{
  uint32_t cd[8], rd = p->regs[R_RDRBASE / 4] + 32u * p->next, status;
  int i;
  ring_fetch (p, cd);
  if (!(cd[0] & CTL_HOSTRDY))
    {
      sim_log (p->sd, "pkte: descriptor %u is not ready", p->next);
      p->waiting = 0;
      return;
    }
  status = ring_run (p, cd);
  for (i = 1; i < 7; i++)
    bus_write (p->sd, rd + 4u * i, cd[i], 4);
  bus_write (p->sd, rd + 28, (cd[7] & LEN_MASK) | 1u << 23, 4);
  bus_write (p->sd, rd, (cd[0] & ~(0xff0000u | CTL_HOSTRDY)) | CTL_PERDY | status << 16, 4);
  p->results++;
  p->waiting--;
  p->next = p->next >= (p->regs[R_RING_CFG / 4] & 0x3ff) ? 0 : p->next + 1;
  ring_start (p);
}

/* ---- direct host mode ---- */

static void
direct_start (struct pkte *p)
{
  uint32_t len = p->regs[R_LEN / 4] & LEN_MASK;
  if (p->ready && !p->done && !p->ev.armed && len && p->valid >= len)
    sched_in (p->sd, &p->ev, duration (len));
}

static void
direct_done (struct pkte *p)
{
  uint32_t len = p->regs[R_LEN / 4] & LEN_MASK, at, status = STATUS_PAD;
  uint8_t key[32], iv[16];
  struct aes a;
  if (!is_decryption (p->regs[R_SA_CMD0 / 4], p->regs[R_SA_CMD1 / 4]) || len % 16 || len > 4 * BUF_WORDS)
    {
      sim_log (p->sd, "pkte: command %08x %08x with %u bytes is not modelled", p->regs[R_SA_CMD0 / 4],
               p->regs[R_SA_CMD1 / 4], len);
      status = STATUS_COMMAND;
      len = 0;
    }
  words_to_bytes (key, p->regs + R_SA_KEY / 4, 8);
  words_to_bytes (iv, p->regs + R_STATE_IV / 4, 4);
  aes_key (&a, key);
  for (at = 0; at < len; at += 16)
    {
      uint8_t in[16], out[16];
      words_to_bytes (in, p->in + at / 4, 4);
      decrypt (&a, iv, in, out);
      memcpy (p->out + at / 4, out, 16);
    }
  memcpy (p->regs + R_STATE_IV / 4, iv, 16);  /* the next packet goes on from here */
  p->n_out = len / 4;
  p->out_at = p->n_in = p->valid = 0;
  p->done = 1;
  p->ready = 0;
  p->regs[R_CTL / 4] = (p->regs[R_CTL / 4] & ~(0xff0000u | CTL_HOSTRDY)) | CTL_PERDY | status << 16;
}

static void
work_done (bfsim_t *sd, void *arg)
{
  struct pkte *p = arg;
  (void)sd;
  if (CFG_MODE (p->regs[R_CFG / 4]) == RING)
    ring_done (p);
  else
    direct_done (p);
}

/* ---- the registers ---- */

static void
engine_reset (struct pkte *p)
{
  sched_cancel (p->sd, &p->ev);
  p->n_in = p->n_out = p->out_at = p->valid = 0;
  p->ready = p->done = 0;
  p->waiting = p->next = p->results = 0;
}

static uint32_t
status_read (const struct pkte *p)
{
  uint32_t v = 2 | (BUF_WORDS - p->n_in) << 12 | (p->n_out - p->out_at) << 22;
  if (p->n_in < BUF_WORDS)
    v |= 1u << 10;
  if (p->done)
    v |= 1u << 9 | 1u << 5;             /* done, with the pad error */
  return v;
}

static uint32_t
pkte_read (bfdev_t *d, uint32_t off, int sz)
{
  struct pkte *p = d->priv;
  (void)sz;
  if (off >= R_DATA)
    return p->out_at < p->n_out ? p->out[p->out_at++] : 0;
  switch (off)
    {
    case R_CDSC:
      return p->waiting;
    case R_RDSC:
      return p->results;
    case R_STAT:
      return status_read (p);
    }
  return p->regs[off / 4];
}

static void
pkte_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct pkte *p = d->priv;
  (void)sz;
  if (off >= R_DATA)
    {
      if (p->n_in < BUF_WORDS)
        p->in[p->n_in++] = val;
      return;
    }
  switch (off)
    {
    case R_CFG:
      if (val & (CFG_RSTPE | CFG_RSTRING))
        engine_reset (p);
      break;
    case R_CDSC:
      if (CFG_MODE (p->regs[R_CFG / 4]) == RING)
        {
          p->waiting += val & 0xff;
          ring_start (p);
        }
      return;
    case R_RDSC:
      val &= 0xff;
      p->results -= val < p->results ? val : p->results;
      if (CFG_MODE (p->regs[R_CFG / 4]) == DIRECT)
        p->done = 0;
      return;
    case R_INBUF:
      p->valid += val;
      direct_start (p);
      return;
    case R_OUTBUF:                      /* the reads themselves count */
    case R_STAT:
      return;
    case R_SA_RDY:
      p->ready = 1;
      direct_start (p);
      return;
    }
  p->regs[off / 4] = val;
}

void
pkte_init (bfsim_t *sd)
{
  struct pkte *p = calloc (1, sizeof *p);
  p->sd = sd;
  p->ev.fn = work_done;
  p->ev.arg = p;
  p->ev.name = "pkte";
  p->regs[R_CLK / 4] = 1;
  aes_make_boxes ();
  sim_keep (p, sizeof *p, KEEP_RESET);
  dev_add (sd, "PKTE0", 0x200e0000, 0x1000, pkte_read, pkte_write, p);
}
