/* Two small devices for the unit's port.

   A MIDI device (`midi`), as a keyboard has it: an audio control interface
   that names one MIDI interface with a bulk endpoint each way.  `jacks=N`
   gives it more cables, `alone` leaves out the control interface, `id=V:P`
   sets the numbers, `serial=TEXT` the serial number.  What it gets goes to
   the log as packets of 4 bytes; `usb device midi HEX` makes it send a MIDI
   stream, `usb device packets HEX` packets as they are.

   Any other device (`other`) by its descriptors: `config=HEX`, all of the
   configuration, whose length is put right, and `device=HEX`, the first
   bytes of the device descriptor.  It has a MIDI device's endpoints, 1 in
   and 2 out.  */
#include "usb_device.h"

struct queue { uint8_t b[0x8000]; int from, to; };

int
device_number_pair (const char *w, int *vendor, int *product)
{
  return !w || sscanf (w, "%x:%x", (unsigned *)vendor, (unsigned *)product) == 2;
}

/* A MIDI interface with endpoints 2 out and 1 in.  */
void
device_add_midi (struct device *d, int interface, int jacks)
{
  const int size = d->full ? 64 : 512, total = 7 + jacks * (2 * 6 + 2 * 9) + 2 * (9 + 4 + jacks);
  uint8_t end[4 + 16];
  int i;
  d->midi = calloc (1, sizeof (struct queue));
  device_add (d, (const uint8_t[]){ 9, 4, (uint8_t)interface, 0, 2, 1, 3, 0, 0 }, 9);
  device_add (d, (const uint8_t[]){ 7, 0x24, 1, 0, 1, (uint8_t)total, (uint8_t)(total >> 8) }, 7);
  for (i = 0; i < jacks; i++)
    {
      const uint8_t id = (uint8_t)(4 * i + 1);
      device_add (d, (const uint8_t[]){ 6, 0x24, 2, 1, id, 0, 6, 0x24, 2, 2, (uint8_t)(id + 1), 0 }, 12);
      device_add (d, (const uint8_t[]){ 9, 0x24, 3, 1, (uint8_t)(id + 2), 1, (uint8_t)(id + 1), 1, 0,
                                        9, 0x24, 3, 2, (uint8_t)(id + 3), 1, id, 1, 0 }, 18);
    }
  end[0] = (uint8_t)(4 + jacks), end[1] = 0x25, end[2] = 1, end[3] = (uint8_t)jacks;
  for (i = 0; i < jacks; i++)
    end[4 + i] = (uint8_t)(4 * i + 1);
  device_add (d, (const uint8_t[]){ 9, 5, 0x02, 2, (uint8_t)size, (uint8_t)(size >> 8), 0, 0, 0 }, 9);
  device_add (d, end, 4 + jacks);
  for (i = 0; i < jacks; i++)
    end[4 + i] = (uint8_t)(4 * i + 3);
  device_add (d, (const uint8_t[]){ 9, 5, 0x81, 2, (uint8_t)size, (uint8_t)(size >> 8), 0, 0, 0 }, 9);
  device_add (d, end, 4 + jacks);
}

static int
make_midi (struct device *d, int argc, char **argv)
{
  static const uint8_t control[] = { 9, 4, 0, 0, 0, 1, 1, 0, 0, 9, 0x24, 1, 0, 1, 9, 0, 1, 1 };
  const char *w = device_word (argc, argv, "jacks"), *serial = device_word (argc, argv, "serial");
  const int alone = device_has (argc, argv, "alone"), jacks = w ? atoi (w) : 1;
  int vendor = 0x1209, product = 0x0001;
  if (jacks < 1 || jacks > 4 || !device_number_pair (device_word (argc, argv, "id"), &vendor, &product))
    return 0;
  device_is (d, vendor, product, 0, "Bench", "Keys", serial ? strdup (serial) : NULL);
  device_config (d, 1 + !alone, 100);
  if (!alone)
    device_add (d, control, sizeof control);
  device_add_midi (d, !alone, jacks);
  return 1;
}

int
device_check_midi (int argc, char **argv)
{
  int len;
  uint8_t *b;
  if (argc < 2 || (strcmp (argv[0], "midi") && strcmp (argv[0], "packets")))
    return 0;
  b = usb_bytes_of (argc - 1, argv + 1, &len);
  free (b);
  return b != NULL;
}

void
device_request_midi (struct device *d, int argc, char **argv)
{
  struct queue *q = d->midi;
  int len, n;
  uint8_t *b = usb_bytes_of (argc - 1, argv + 1, &len), *packets = malloc (4 * len + 4);
  n = argv[0][0] == 'm' ? usb_midi_events (b, len, packets) : len;
  if (argv[0][0] != 'm')
    memcpy (packets, b, len);
  if (q->from == q->to)
    q->from = q->to = 0;
  if (q->to + n <= (int)sizeof q->b)
    {
      memcpy (q->b + q->to, packets, n);
      q->to += n;
      device_say_hex (d, "midi <", packets, n);
    }
  free (packets);
  free (b);
  usb_device_changed (d->sd);
}

void
device_reset_midi (struct device *d)
{
  struct queue *q = d->midi;
  if (q)
    q->from = q->to = 0;
}

enum usb_answer
device_in_midi (struct device *d, int ep, struct usb_packet *p)
{
  struct queue *q = d->midi;
  const int size = d->high ? 512 : 64;
  if (ep != 1 || q->from == q->to)
    return USB_NAK;
  p->len = q->to - q->from < size ? q->to - q->from : size;
  memcpy (p->data, q->b + q->from, p->len);
  q->from += p->len;
  return USB_ACK;
}

enum usb_answer
device_out_midi (struct device *d, int ep, const struct usb_packet *p)
{
  if (ep == 2)
    device_say_hex (d, "midi >", p->data, p->len);
  return USB_ACK;
}

const struct kind kind_midi = {
  .name = "midi", .make = make_midi, .check = device_check_midi, .request = device_request_midi,
  .reset = device_reset_midi, .in = device_in_midi, .out = device_out_midi
};

/* ---- any other ---- */

static int
make_other (struct device *d, int argc, char **argv)
{
  static const char *const words[] = { "device", "config" };
  int k, len;
  d->midi = calloc (1, sizeof (struct queue));
  device_is (d, 0x1209, 0x0004, 0, "Bench", "Other", "1");
  for (k = 0; k < 2; k++)
    {
      char *w = (char *)device_word (argc, argv, words[k]);
      const int most = k ? sizeof d->config : sizeof d->device;
      uint8_t *b = w ? usb_bytes_of (1, &w, &len) : NULL;
      if (!w && !k)
        continue;
      if (!b || !len || len > most)
        {
          free (b);
          return 0;
        }
      memcpy (k ? d->config : d->device, b, len);
      if (k)
        {
          d->config_len = len;
          d->config[2] = (uint8_t)len;
          d->config[3] = (uint8_t)(len >> 8);
        }
      free (b);
    }
  return 1;
}

const struct kind kind_other = {
  .name = "other", .make = make_other, .check = device_check_midi, .request = device_request_midi,
  .reset = device_reset_midi, .in = device_in_midi, .out = device_out_midi
};
