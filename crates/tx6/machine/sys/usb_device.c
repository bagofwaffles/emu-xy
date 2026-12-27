/* The device at the unit's port while the unit is the host.  This is what all
   devices have in common: descriptors, the standard requests, the stages of a
   control transfer, the data toggles and halts, and the words of the script.
   A packet with the wrong toggle is acknowledged and thrown away, as a real
   device does it, and logged: with it a host has lost data.  */
#include "usb_device.h"
#include <ctype.h>
#include <stdarg.h>

static struct device *at_port;

static const struct kind *const kinds[] = { &kind_hub, &kind_midi, &kind_sound, &kind_disk, &kind_other };
enum { KINDS = sizeof kinds / sizeof *kinds };

/* ---- the log ---- */

void
device_say (struct device *d, const char *fmt, ...)
{
  char line[1024];
  va_list ap;
  va_start (ap, fmt);
  vsnprintf (line, sizeof line, fmt, ap);
  va_end (ap);
  ev_line (d->sd, "usb device %d %s", d->number, line);
}

void
device_say_hex (struct device *d, const char *head, const uint8_t *p, int n)
{
  char line[80];
  snprintf (line, sizeof line, "usb device %d %s", d->number, head);
  ev_hex (d->sd, d->sd->cycles, line, p, (uint32_t)n);
}

/* ---- descriptors ---- */

void
device_is (struct device *d, int vendor, int product, int class, const char *maker, const char *product_name,
           const char *serial)
{
  const uint8_t b[18] = { 18, 1, 0, 2, (uint8_t)(class >> 16), (uint8_t)(class >> 8), (uint8_t)class, 64,
                          (uint8_t)vendor, (uint8_t)(vendor >> 8), (uint8_t)product, (uint8_t)(product >> 8),
                          0, 1, maker ? 1 : 0, product_name ? 2 : 0, serial ? 3 : 0, 1 };
  memcpy (d->device, b, sizeof b);
  d->string[1] = maker;
  d->string[2] = product_name;
  d->string[3] = serial;
}

void
device_config (struct device *d, int interfaces, int milliamps)
{
  const uint8_t b[9] = { 9, 2, 0, 0, (uint8_t)interfaces, 1, 0, 0x80, (uint8_t)(milliamps / 2) };
  memcpy (d->config, b, sizeof b);
  d->config_len = sizeof b;
  d->config[2] = sizeof b;
}

void
device_add (struct device *d, const uint8_t *bytes, int n)
{
  if (d->config_len + n > (int)sizeof d->config)
    return;
  memcpy (d->config + d->config_len, bytes, n);
  d->config_len += n;
  d->config[2] = (uint8_t)d->config_len;
  d->config[3] = (uint8_t)(d->config_len >> 8);
}

static int
text (const char *s, uint8_t *b)
{
  int n = 2;
  for (; *s; s++, n += 2)
    b[n] = (uint8_t)*s, b[n + 1] = 0;
  b[0] = (uint8_t)n;
  b[1] = 3;
  return n;
}

/* The endpoints of an interface start again with the first toggle.  */
static void
interface_starts (struct device *d, int interface, int alternate)
{
  int i, here = 0;
  for (i = 0; i + 1 < d->config_len && d->config[i] >= 2; i += d->config[i])
    {
      const uint8_t *p = d->config + i;
      if (p[1] == 4)
        here = p[2] == interface && p[3] == alternate;
      if (p[1] == 5 && here)
        {
          uint16_t *toggle = p[2] & 0x80 ? &d->toggle_in : &d->toggle_out;
          *toggle &= ~(1u << (p[2] & 15));
        }
    }
}

/* ---- control transfers ---- */

static int
standard (struct device *d, const uint8_t s[8], uint8_t *b)
{
  const int value = s[2] | s[3] << 8, index = s[4] | s[5] << 8;
  uint16_t *halt = s[4] & 0x80 ? &d->halt_in : &d->halt_out, *toggle = s[4] & 0x80 ? &d->toggle_in : &d->toggle_out;
  switch (s[0] << 8 | s[1])
    {
    case 0x8006:
      if (value >> 8 == 1)
        return memcpy (b, d->device, 18), 18;
      if (value == 0x200)
        return memcpy (b, d->config, d->config_len), d->config_len;
      if (value == 0x300)
        return memcpy (b, "\4\3\x09\x04", 4), 4;
      if (value >> 8 == 3 && (value & 255) <= DEVICE_STRINGS && d->string[value & 255])
        return text (d->string[value & 255], b);
      return -1;
    case 0x0005:
      return 0;                 /* at the end of the status stage */
    case 0x0009:
      d->configured = value;
      d->toggle_in = d->toggle_out = d->halt_in = d->halt_out = 0;
      memset (d->alternate, 0, sizeof d->alternate);
      return 0;
    case 0x8008:
      return b[0] = (uint8_t)d->configured, 1;
    case 0x010b:
      if (index >= 8)
        return -1;
      d->alternate[index] = (uint8_t)value;
      interface_starts (d, index, value);
      if (d->kind->alternate)
        d->kind->alternate (d, index, value);
      return 0;
    case 0x810a:
      return b[0] = index < 8 ? d->alternate[index] : 0, 1;
    case 0x0201:
      if (value)
        return -1;
      *halt &= ~(1u << (index & 15));
      *toggle &= ~(1u << (index & 15));
      return 0;
    case 0x8000: case 0x8100: case 0x8200:
      b[0] = (s[0] == 0x82 && (*halt >> (index & 15) & 1));
      b[1] = 0;
      return 2;
    }
  return d->kind->control ? d->kind->control (d, s, b, s[6] | s[7] << 8) : -1;
}

/* Whether a request is in a list of the script: each entry is the beginning of its 8 bytes in hexadecimal, a dot stands
   for any digit.  */
static int
listed (const char *list, const uint8_t s[8])
{
  char hex[17];
  int i, k;
  for (i = 0; i < 8; i++)
    snprintf (hex + 2 * i, 3, "%02x", s[i]);
  while (list && *list)
    {
      for (k = 0; k < 16 && list[k] && list[k] != ',' && (list[k] == '.' || list[k] == hex[k]); k++)
        ;
      if (k && (k == 16 || !list[k] || list[k] == ','))
        return 1;
      list = strchr (list, ',');
      list += list != NULL;
    }
  return 0;
}

static void
decide (struct device *d)
{
  const uint8_t *s = d->setup;
  const int want = s[6] | s[7] << 8, r = listed (d->refuses, s) ? -1 : standard (d, s, d->data);
  char head[64];
  snprintf (head, sizeof head, "request %02x %02x %04x %04x %04x", s[0], s[1], s[2] | s[3] << 8, s[4] | s[5] << 8, want);
  d->stalled = r < 0;
  if (r < 0)
    device_say (d, "%s stall", head);
  else if (s[0] & 0x80)
    device_say (d, "%s gives %d", head, r < want ? r : want);
  else if (want)
    device_say_hex (d, head, d->data, want < 64 ? want : 64);
  else
    device_say (d, "%s", head);
  if (s[0] & 0x80)
    d->len = r < want ? r : want;
}

static enum usb_answer
control_setup (struct device *d, const struct usb_packet *p)
{
  memcpy (d->setup, p->data, 8);
  d->at = 0;
  d->len = d->setup[6] | d->setup[7] << 8;
  d->stalled = 0;
  d->silent = listed (d->mute, p->data);
  if (d->silent)
    {
      device_say_hex (d, "request without an answer", p->data, 8);
      return USB_ACK;
    }
  if (d->len > (int)sizeof d->data)
    d->len = sizeof d->data;
  if ((d->setup[0] & 0x80) || !d->len)
    decide (d);
  return USB_ACK;
}

/* The toggles are the first one after the request, and the second in the
   status stage; those that the host used are checked.  */
static enum usb_answer
control_in (struct device *d, int *toggle, struct usb_packet *p)
{
  const int size = d->device[7];
  p->len = p->more = 0;
  if (d->silent)
    return USB_NAK;
  if (d->stalled)
    return USB_STALL;
  if (!(d->setup[0] & 0x80))
    {
      if (d->at < d->len)
        return USB_NAK;
      *toggle = 1;
      if (d->setup[0] == 0 && d->setup[1] == 5)
        d->address = d->setup[2];
      return USB_ACK;
    }
  p->len = d->len - d->at < size ? d->len - d->at : size;
  memcpy (p->data, d->data + d->at, p->len);
  if (*toggle != (d->at / size + 1 & 1))
    device_say (d, "endpoint 0: the host waits for the other toggle");
  *toggle = d->at / size + 1 & 1;
  d->at += p->len;
  return USB_ACK;
}

static enum usb_answer
control_out (struct device *d, int toggle, const struct usb_packet *p)
{
  const int size = d->device[7];
  if (d->silent)
    return USB_NAK;
  if (d->stalled)
    return USB_STALL;
  if (d->setup[0] & 0x80)
    {
      if (!toggle || p->len)
        device_say (d, "endpoint 0: a wrong status stage");
      return USB_ACK;
    }
  if (toggle != (d->at / size + 1 & 1))
    {
      device_say (d, "endpoint 0: a packet with the wrong toggle");
      return USB_ACK;
    }
  if (d->at + p->len > d->len)
    return USB_STALL;
  memcpy (d->data + d->at, p->data, p->len);
  d->at += p->len;
  if (d->at == d->len)
    decide (d);
  return USB_ACK;
}

/* ---- tokens ---- */

static enum usb_answer
other_in (struct device *d, const struct usb_target *to, int *toggle, struct usb_packet *p)
{
  const uint16_t bit = (uint16_t)(1u << to->ep);
  enum usb_answer a;
  if (d->halt_in & bit)
    return USB_STALL;
  a = d->kind->in ? d->kind->in (d, to->ep, p) : USB_NAK;
  if (a != USB_ACK || to->iso)
    return a;
  if (*toggle != !!(d->toggle_in & bit))
    device_say (d, "endpoint %d: the host waits for the other toggle, %d bytes lost", to->ep, p->len);
  *toggle = !!(d->toggle_in & bit);
  d->toggle_in ^= bit;
  return a;
}

static enum usb_answer
other_out (struct device *d, const struct usb_target *to, int toggle, const struct usb_packet *p)
{
  const uint16_t bit = (uint16_t)(1u << to->ep);
  enum usb_answer a;
  if (d->halt_out & bit)
    return USB_STALL;
  if (!to->iso && toggle != !!(d->toggle_out & bit))
    {
      device_say (d, "endpoint %d: a packet with the wrong toggle, %d bytes lost", to->ep, p->len);
      return USB_ACK;
    }
  a = d->kind->out ? d->kind->out (d, to->ep, p) : USB_NAK;
  if (a == USB_ACK && !to->iso)
    d->toggle_out ^= bit;
  return a;
}

enum usb_answer
usb_device_token (bfsim_t *sd, enum usb_token what, const struct usb_target *to, int *toggle, struct usb_packet *p)
{
  struct device *d = at_port;
  if (d && d->address != to->address && d->kind == &kind_hub)
    d = hub_reach (d, to->address);
  if (!d || d->address != to->address)
    return USB_SILENT;
  /* a slower device hears only what the hub splits for it */
  if (d->hub && d->hub->high && !d->high && (to->hub != d->hub->address || to->port != d->number))
    return USB_SILENT;
  if (what == USB_SETUP)
    return control_setup (d, p);
  if (!to->ep)
    return what == USB_IN ? control_in (d, toggle, p) : control_out (d, *toggle, p);
  if (!d->configured)
    return USB_SILENT;
  return what == USB_IN ? other_in (d, to, toggle, p) : other_out (d, to, *toggle, p);
}

int
usb_device_high (void)
{
  return at_port && !at_port->full;
}

void
usb_device_reset (bfsim_t *sd, int high_speed)
{
  if (!at_port)
    return;
  at_port->high = high_speed;
  at_port->address = at_port->configured = 0;
  at_port->toggle_in = at_port->toggle_out = at_port->halt_in = at_port->halt_out = 0;
  device_say (at_port, "reset %s speed", high_speed ? "high" : "full");
  if (at_port->kind->reset)
    at_port->kind->reset (at_port);
}

/* ---- the script ---- */

const char *
device_word (int argc, char **argv, const char *key)
{
  const size_t n = strlen (key);
  int i;
  for (i = 0; i < argc; i++)
    if (!strncmp (argv[i], key, n) && argv[i][n] == '=')
      return argv[i] + n + 1;
  return NULL;
}

int
device_has (int argc, char **argv, const char *word)
{
  int i;
  for (i = 0; i < argc; i++)
    if (!strcmp (argv[i], word))
      return 1;
  return 0;
}

static const struct kind *
kind_of (const char *name)
{
  int i;
  for (i = 0; i < KINDS; i++)
    if (!strcmp (kinds[i]->name, name))
      return kinds[i];
  return usb_phone && !strcmp (usb_phone->device->name, name) ? usb_phone->device : NULL;
}

static char *
copy_word (int argc, char **argv, const char *key)
{
  const char *w = device_word (argc, argv, key);
  return w ? strdup (w) : NULL;
}

static void
forget (struct device *d)
{
  free (d->refuses);
  free (d->mute);
  free (d->own);
  free (d->midi);
  free (d);
}

struct device *
device_new (bfsim_t *sd, int argc, char **argv)
{
  struct device *d = calloc (1, sizeof *d);
  d->sd = sd;
  d->kind = kind_of (argv[0]);
  d->full = device_has (argc, argv, "full");
  d->refuses = copy_word (argc, argv, "refuse");
  d->mute = copy_word (argc, argv, "mute");
  if (d->kind->make (d, argc - 1, argv + 1))
    return d;
  forget (d);
  return NULL;
}

void
device_free (struct device *d)
{
  if (d->kind->gone)
    d->kind->gone (d);
  forget (d);
}

/* A number of a hub's port may come first; 0 is the unit's own port.  */
static int
port_of (int *argc, char ***argv)
{
  int port = 0;
  if (*argc && isdigit ((unsigned char)(*argv)[0][0]) && !(*argv)[0][1])
    {
      port = (*argv)[0][0] - '0';
      ++*argv;
      --*argc;
    }
  return port;
}

int
usb_device_check (int argc, char **argv)
{
  const char *what = argc ? argv[0] : "";
  int port, i;
  if (!argc)
    return 0;
  argc--;
  argv++;
  if (!strcmp (what, "overload"))
    return !argc;
  if (strcmp (what, "attach") && strcmp (what, "detach") && strcmp (what, "device"))
    return 0;
  port = port_of (&argc, &argv);
  if (port > HUB_PORTS)
    return 0;
  if (what[0] == 'a')
    return argc && kind_of (argv[0]);
  if (what[3] == 'a')
    return !argc;
  for (i = 0; i < KINDS; i++)
    if (kinds[i]->check && kinds[i]->check (argc, argv))
      return 1;
  return 0;
}

static void
attach (bfsim_t *sd, int port, int argc, char **argv)
{
  struct device *d = device_new (sd, argc, argv);
  if (!d)
    {
      ev_line (sd, "usb device %d not made: a word that a %s does not know", port, argv[0]);
      return;
    }
  if (port)
    {
      if (!at_port || at_port->kind != &kind_hub || !hub_attach (at_port, port, d))
        {
          ev_line (sd, "usb device %d not attached: there is no hub", port);
          device_free (d);
          return;
        }
    }
  else
    {
      if (at_port)
        device_free (at_port);
      at_port = d;
      usb_port (sd, 1);
    }
  device_say (d, "attached %s", argv[0]);
}

void
usb_device_request (bfsim_t *sd, int argc, char **argv)
{
  const char *what = argv[0];
  struct device *d;
  int port;
  argc--;
  argv++;
  if (!strcmp (what, "overload"))
    {
      usb_port_overload (sd);
      return;
    }
  port = port_of (&argc, &argv);
  if (what[0] == 'a')
    {
      attach (sd, port, argc, argv);
      return;
    }
  d = port && at_port && at_port->kind == &kind_hub ? hub_child (at_port, port) : port ? NULL : at_port;
  if (!d)
    ev_line (sd, "usb device %d is not there", port);
  else if (what[3] == 'a')
    {
      device_say (d, "detached");
      if (port)
        hub_attach (at_port, port, NULL);
      else
        {
          at_port = NULL;
          usb_port (sd, 0);
        }
      device_free (d);
    }
  else if (d->kind->check && d->kind->check (argc, argv))
    d->kind->request (d, argc, argv);
  else
    device_say (d, "does not know %s", argc ? argv[0] : "that");
}

void
usb_device_end (void)
{
  if (!at_port)
    return;
  device_free (at_port);
  at_port = NULL;
}
