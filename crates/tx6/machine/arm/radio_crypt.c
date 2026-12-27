/* The nRF52840's AES parts that the radio works with: ECB (one block), CCM
   (packets of Bluetooth Low Energy) and AAR (resolvable addresses).  The
   results are made at once; the events come when the hardware would be done.
   When CCM decrypts a packet that is still coming in, it works at the
   packet's end.  */
#include "nrf52_parts.h"
#include "../sys/aes.h"

#define R(p, off) ((p)->regs[(off) / 4])

/* ---- AES-128 ---- */

void
aes128 (const uint8_t key[16], const uint8_t in[16], uint8_t out[16])
{
  uint8_t k[16], s[16], t[16], rcon = 1;
  int round, i;
  aes_make_boxes ();
  memcpy (k, key, 16);
  for (i = 0; i < 16; i++)
    s[i] = in[i] ^ k[i];
  for (round = 1; round <= 10; round++)
    {
      for (i = 0; i < 16; i++)
        t[i] = aes_box[s[(i + 4 * (i & 3)) & 15]];
      for (i = 0; i < 16; i += 4)
        {
          uint8_t all = t[i] ^ t[i + 1] ^ t[i + 2] ^ t[i + 3], first = t[i];
          int j;
          for (j = 0; j < 4; j++)
            s[i + j] = round == 10 ? t[i + j] : t[i + j] ^ all ^ aes_times (t[i + j] ^ (j < 3 ? t[i + j + 1] : first), 2);
        }
      k[0] ^= aes_box[k[13]] ^ rcon;
      k[1] ^= aes_box[k[14]];
      k[2] ^= aes_box[k[15]];
      k[3] ^= aes_box[k[12]];
      for (i = 4; i < 16; i++)
        k[i] ^= k[i - 4];
      rcon = aes_times (rcon, 2);
      for (i = 0; i < 16; i++)
        s[i] ^= k[i];
    }
  memcpy (out, s, 16);
}

/* ---- ECB ---- */

struct crypt { ev_t done; int what; int waiting; };
enum { ECB_DONE, KEYS_DONE, CRYPT_DONE, RESOLVED };

static void
ecb_task (nperiph_t *p, uint32_t off)
{
  struct crypt *c = p->priv;
  uint8_t *d;
  if (off == 0x004)
    {
      if (c->done.armed)
        nrf_event (p, 0x104);
      sched_cancel (p->n->sd, &c->done);
    }
  if (off || !dma_reaches (p, R (p, 0x504), 48))
    return;
  d = nrf_ram_at (p->n, R (p, 0x504));
  aes128 (d, d + 16, d + 32);
  c->what = ECB_DONE;
  sched_in (p->n->sd, &c->done, US (6));
}

/* ---- CCM ---- */

static void
ccm_block (const uint8_t *key, uint8_t *x, const uint8_t *b, int n)
{
  int i;
  for (i = 0; i < n; i++)
    x[i] ^= b[i];
  aes128 (key, x, x);
}

static void
ccm_work (nperiph_t *p)
{
  struct nrf *n = p->n;
  struct crypt *c = p->priv;
  int decrypt = R (p, 0x504) & 1, len, i, k;
  const uint8_t *conf, *in;
  uint8_t *out, nonce[13], a[16] = { 1 }, b[16] = { 0x49 }, x[16] = { 0 }, mic[16], key[16], copy[260], head;
  char hex[2 * 260 + 1];
  c->waiting = 0;
  if (!dma_reaches (p, R (p, 0x508), 33) || !dma_reaches (p, R (p, 0x50c), 3) || !dma_reaches (p, R (p, 0x510), 3))
    return;
  conf = nrf_ram_at (n, R (p, 0x508));
  in = nrf_ram_at (n, R (p, 0x50c));
  out = nrf_ram_at (n, R (p, 0x510));
  len = in[1];
  if (!(R (p, 0x504) >> 24 & 1))
    len &= 0x1f;
  if (!dma_reaches (p, R (p, 0x50c), 3 + len) || !dma_reaches (p, R (p, 0x510), 3 + len + 4))
    return;
  memcpy (key, conf, 16);
  memcpy (nonce, conf + 16, 5);
  nonce[4] = (nonce[4] & 0x7f) | conf[24] << 7;
  memcpy (nonce + 5, conf + 25, 8);
  head = in[0];
  memcpy (copy, in + 3, len);
  R (p, 0x400) = 1;
  if (decrypt && len)
    len = len < 4 ? 0 : len - 4;
  memcpy (a + 1, nonce, 13);
  memcpy (b + 1, nonce, 13);
  b[14] = 0;
  b[15] = len;
  if (len)
    {
      uint8_t plain[260], s[16], first[16] = { 0, 1, head & 0xe3 };
      aes128 (key, a, mic);                         /* the key stream of the check value */
      for (i = 0; i < len; i += 16)
        {
          a[15] = i / 16 + 1;
          aes128 (key, a, s);
          for (k = i; k < i + 16 && k < len; k++)
            plain[k] = copy[k] ^ s[k - i];
        }
      ccm_block (key, x, b, 16);
      ccm_block (key, x, first, 16);
      for (i = 0; i < len; i += 16)
        ccm_block (key, x, (decrypt ? plain : copy) + i, len - i < 16 ? len - i : 16);
      for (i = 0; i < 4; i++)
        mic[i] ^= x[i];
      memcpy (out + 3, plain, len);
      if (decrypt)
        R (p, 0x400) = !memcmp (mic, copy + len, 4);
      else
        memcpy (out + 3 + len, mic, 4);
      if (n->sd->ev_radio)
        {
          for (i = 0; i < len; i++)
            sprintf (hex + 2 * i, "%02x", (decrypt ? plain : copy)[i]);
          ev_line (n->sd, "radio %s %02x%02x%s%s", decrypt ? "decrypted" : "encrypts", head, len, hex,
                   R (p, 0x400) ? "" : " wrong check value");
        }
    }
  out[0] = head;
  out[1] = !len ? 0 : decrypt ? len : len + 4;
  out[2] = in[2];
}

/* Called by the radio when the packet that CCM waits for is in the RAM.  */
void
crypt_radio_end (struct nrf *n)
{
  struct crypt *c = n->ccm->priv;
  if (!c->waiting)
    return;
  ccm_work (n->ccm);
  c->what = CRYPT_DONE;
  sched_in (n->sd, &c->done, US (2));
}

static void
ccm_task (nperiph_t *p, uint32_t off)
{
  struct crypt *c = p->priv;
  bfsim_t *sd = p->n->sd;
  if (R (p, 0x500) == 3)                            /* AAR */
    {
      const int keys = R (p, 0x504) & 0x1f;     /* NIRK */
      int i, k;
      if (off)
        {
          sched_cancel (sd, &c->done);
          return;
        }
      R (p, 0x400) = 0;
      R (p, 0x108) = R (p, 0x104) = 0;
      c->what = RESOLVED;
      c->waiting = 0;
      if (dma_reaches (p, R (p, 0x510), 9) && dma_reaches (p, R (p, 0x508), 16 * keys))
        {
          const uint8_t *a = nrf_ram_at (p->n, R (p, 0x510)) + 3;
          for (i = 0; i < keys && !c->waiting; i++)
            {
              uint8_t r[16] = { 0 }, h[16];
              for (k = 0; k < 3; k++)
                r[13 + k] = a[5 - k];
              aes128 (nrf_ram_at (p->n, R (p, 0x508)) + 16 * i, r, h);
              if ((a[5] & 0xc0) == 0x40 && h[13] == a[2] && h[14] == a[1] && h[15] == a[0])
                {
                  R (p, 0x400) = i;
                  c->waiting = 1;
                }
            }
        }
      sched_in (sd, &c->done, US (6));
      return;
    }
  switch (off)
    {
    case 0x000:                                     /* KSGEN */
      if (!is_enabled (p, 2))
        break;
      c->waiting = 0;
      c->what = KEYS_DONE;
      sched_in (sd, &c->done, US (8));
      break;
    case 0x004:                                     /* CRYPT */
      if (!is_enabled (p, 2))
        break;
      if ((R (p, 0x504) & 1) && radio_receiving_to (p->n->radio, R (p, 0x50c)))
        c->waiting = 1;
      else
        {
          ccm_work (p);
          c->what = CRYPT_DONE;
          sched_in (sd, &c->done, US (4));
        }
      break;
    case 0x008:
      sched_cancel (sd, &c->done);
      c->waiting = 0;
      break;
    }
}

static void
crypt_done (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct crypt *c = p->priv;
  (void)sd;
  switch (c->what)
    {
    case ECB_DONE: nrf_event (p, 0x100); break;
    case KEYS_DONE:
      nrf_event (p, 0x100);
      if (R (p, 0x200) & 1)
        ccm_task (p, 0x004);
      break;
    case CRYPT_DONE: nrf_event (p, 0x104); break;
    case RESOLVED:
      nrf_event (p, c->waiting ? 0x104 : 0x108);
      nrf_event (p, 0x100);
      c->waiting = 0;
      break;
    }
}

void
crypt_stop (nperiph_t *ecb, nperiph_t *ccm)
{
  sched_cancel (ecb->n->sd, &((struct crypt *)ecb->priv)->done);
  sched_cancel (ccm->n->sd, &((struct crypt *)ccm->priv)->done);
  ((struct crypt *)ccm->priv)->waiting = 0;
}

void
crypt_make (nperiph_t *ecb, nperiph_t *ccm)
{
  struct crypt *c = calloc (2, sizeof *c);
  ecb->priv = c;
  ecb->task = ecb_task;
  ccm->priv = c + 1;
  ccm->task = ccm_task;
  c[0].done.fn = c[1].done.fn = crypt_done;
  c[0].done.arg = ecb;
  c[1].done.arg = ccm;
  c[0].done.name = "ecb";
  c[1].done.name = "ccm";
}
