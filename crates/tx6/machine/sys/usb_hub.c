/* A hub with four ports for the unit's port, with one transaction
   translator.  `usb attach N KIND` puts a device at its port N, `usb device
   short N` makes a port report too much current.  */
#include "usb_device.h"

enum
{
  CONNECTION = 0x0001, ENABLE = 0x0002, SUSPEND = 0x0004, OVER_CURRENT = 0x0008, RESET = 0x0010, POWER = 0x0100,
  HIGH_SPEED = 0x0400
};

struct port { struct hub *hub; struct device *child; uint16_t status, change; ev_t ev; };
struct hub { struct device *d; struct port port[HUB_PORTS]; };

static int
make (struct device *d, int argc, char **argv)
{
  struct hub *h = calloc (1, sizeof *h);
  int i;
  d->own = h;
  h->d = d;
  for (i = 0; i < HUB_PORTS; i++)
    h->port[i].hub = h;
  device_is (d, 0x1209, 0x0010, d->full ? 0x090000 : 0x090001, "Bench", "Hub", NULL);
  device_config (d, 1, 100);
  device_add (d, (const uint8_t[]){ 9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, 1, 0, 12 }, 16);
  if (!d->full)
    d->config[9 + 7] = 0;
  return !argc || (argc == 1 && d->full);
}

struct device *
hub_child (struct device *d, int port)
{
  return ((struct hub *)d->own)->port[port - 1].child;
}

struct device *
hub_reach (struct device *d, int address)
{
  struct hub *h = d->own;
  int i;
  for (i = 0; i < HUB_PORTS; i++)
    if (h->port[i].child && (h->port[i].status & ENABLE) && h->port[i].child->address == address)
      return h->port[i].child;
  return NULL;
}

static void
changes (struct port *p, int bits)
{
  p->change |= bits;
  usb_device_changed (p->hub->d->sd);
}

int
hub_attach (struct device *d, int number, struct device *child)
{
  struct hub *h = d->own;
  struct port *p = &h->port[number - 1];
  if (child && p->child)
    return 0;
  p->child = child;
  if (child)
    {
      child->hub = d;
      child->number = number;
    }
  p->status &= ~(CONNECTION | ENABLE | HIGH_SPEED | RESET);
  if (child && (p->status & POWER))
    p->status |= CONNECTION;
  if (p->status & POWER)
    changes (p, CONNECTION);
  return 1;
}

static void
reset_ends (bfsim_t *sd, void *arg)
{
  struct port *p = arg;
  struct device *c = p->child;
  p->status &= ~RESET;
  if (c)
    {
      c->high = !c->full && p->hub->d->high;
      c->address = c->configured = 0;
      c->toggle_in = c->toggle_out = c->halt_in = c->halt_out = 0;
      p->status |= ENABLE | (c->high ? HIGH_SPEED : 0);
      device_say (c, "reset %s speed", c->high ? "high" : "full");
      if (c->kind->reset)
        c->kind->reset (c);
    }
  changes (p, RESET);
}

static void
feature (struct port *p, int what, int on)
{
  if (what >= 16)
    {
      if (!on)
        p->change &= ~(1u << (what - 16));
      return;
    }
  if (what == 4 && on)
    {
      p->status = (p->status & ~ENABLE) | RESET;
      p->ev.fn = reset_ends;
      p->ev.arg = p;
      p->ev.name = "usb hub reset";
      if (!p->ev.armed)
        sched_in (p->hub->d->sd, &p->ev, MS (10));
      return;
    }
  if (what == 8 && on && !(p->status & POWER))
    {
      p->status |= POWER;
      if (p->child)
        {
          p->status |= CONNECTION;
          changes (p, CONNECTION);
        }
      return;
    }
  if (on)
    p->status |= 1u << what;
  else
    p->status &= ~(1u << what);
}

static int
control (struct device *d, const uint8_t s[8], uint8_t *b, int len)
{
  static const uint8_t descriptor[9] = { 9, 0x29, HUB_PORTS, 0x09, 0, 50, 100, 0, 0xff };
  struct hub *h = d->own;
  const int value = s[2] | s[3] << 8, index = s[4] | s[5] << 8;
  struct port *p = index >= 1 && index <= HUB_PORTS ? &h->port[index - 1] : NULL;
  switch (s[0] << 8 | s[1])
    {
    case 0xa006:
      memcpy (b, descriptor, sizeof descriptor);
      return sizeof descriptor;
    case 0xa000:
      memset (b, 0, 4);
      return 4;
    case 0x2001:
      return 0;
    case 0xa300:
      if (!p)
        return -1;
      b[0] = (uint8_t)p->status, b[1] = (uint8_t)(p->status >> 8);
      b[2] = (uint8_t)p->change, b[3] = (uint8_t)(p->change >> 8);
      return 4;
    case 0x2301: case 0x2303:
      if (!p)
        return -1;
      feature (p, value, s[1] == 3);
      return 0;
    }
  return -1;
}

static void
reset (struct device *d)
{
  struct hub *h = d->own;
  int i;
  for (i = 0; i < HUB_PORTS; i++)
    h->port[i].status = h->port[i].change = 0;
}

static enum usb_answer
in (struct device *d, int ep, struct usb_packet *p)
{
  struct hub *h = d->own;
  int i;
  p->data[0] = 0;
  p->len = 1;
  for (i = 0; i < HUB_PORTS; i++)
    if (h->port[i].change)
      p->data[0] |= 2 << i;
  return p->data[0] ? USB_ACK : USB_NAK;
}

static int
check (int argc, char **argv)
{
  return argc == 2 && !strcmp (argv[0], "short") && atoi (argv[1]) >= 1 && atoi (argv[1]) <= HUB_PORTS;
}

static void
request (struct device *d, int argc, char **argv)
{
  struct hub *h = d->own;
  changes (&h->port[atoi (argv[1]) - 1], OVER_CURRENT);
}

static void
gone (struct device *d)
{
  struct hub *h = d->own;
  int i;
  for (i = 0; i < HUB_PORTS; i++)
    {
      sched_cancel (d->sd, &h->port[i].ev);
      if (h->port[i].child)
        device_free (h->port[i].child);
      h->port[i].child = NULL;
    }
}

const struct kind kind_hub = {
  .name = "hub", .make = make, .check = check, .request = request, .reset = reset, .control = control, .in = in, .gone = gone
};
