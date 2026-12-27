/* The devices that can be at the unit's port while it is the host.  What all
   of them share is in usb_device.c; each kind fills in the rest.  */
#ifndef BF_USB_DEVICE_H
#define BF_USB_DEVICE_H

#include "usb.h"

enum { DEVICE_STRINGS = 4, HUB_PORTS = 4 };

struct device;

struct kind
{
  const char *name;
  int (*make) (struct device *d, int argc, char **argv);        /* 0: it does not know the words */
  int (*check) (int argc, char **argv);                         /* the words after `usb device N` */
  void (*request) (struct device *d, int argc, char **argv);
  void (*reset) (struct device *d);                             /* a bus reset */
  void (*alternate) (struct device *d, int interface, int alternate);
  /* A request that is not a standard one: the bytes moved, or below 0 for a stall.  */
  int (*control) (struct device *d, const uint8_t setup[8], uint8_t *data, int len);
  enum usb_answer (*in) (struct device *d, int ep, struct usb_packet *p);
  enum usb_answer (*out) (struct device *d, int ep, const struct usb_packet *p);
  void (*gone) (struct device *d);
};

struct device
{
  const struct kind *kind;
  bfsim_t *sd;
  int number;                   /* 0 at the unit's port, 1 to 4 at the hub's */
  struct device *hub;
  int full;                     /* it cannot do high speed */
  int high, address, configured;
  uint8_t alternate[8];         /* of an interface */
  uint8_t device[18], config[1024];
  int config_len;
  const char *string[DEVICE_STRINGS + 1];
  /* endpoint 0 */
  uint8_t setup[8], data[4096];
  int len, at, stalled, silent;
  char *refuses, *mute;         /* requests that it stalls, and ones that it never answers */
  /* the others */
  uint16_t toggle_in, toggle_out, halt_in, halt_out;
  void *own;
  void *midi;                   /* usb_midi.c's, of a device with a MIDI interface */
};

/* For the kinds.  */
void device_is (struct device *d, int vendor, int product, int class, const char *maker, const char *product_name,
                const char *serial);
void device_add (struct device *d, const uint8_t *bytes, int n);        /* to the configuration */
void device_config (struct device *d, int interfaces, int milliamps);   /* its first descriptor */
void device_say (struct device *d, const char *fmt, ...) PRINTF_LIKE (2, 3);
void device_say_hex (struct device *d, const char *head, const uint8_t *p, int n);
/* `key=` among the words, the value or NULL.  */
const char *device_word (int argc, char **argv, const char *key);
int device_has (int argc, char **argv, const char *word);

int device_number_pair (const char *w, int *vendor, int *product);      /* `V:P`; NULL leaves them */

/* usb_midi.c: a MIDI interface in any device */
void device_add_midi (struct device *d, int interface, int jacks);
int device_check_midi (int argc, char **argv);
void device_request_midi (struct device *d, int argc, char **argv);
void device_reset_midi (struct device *d);
enum usb_answer device_in_midi (struct device *d, int ep, struct usb_packet *p);
enum usb_answer device_out_midi (struct device *d, int ep, const struct usb_packet *p);

/* usb_device.c, for the hub: a device made from a script's words, and taken away again.  */
struct device *device_new (bfsim_t *sd, int argc, char **argv);
void device_free (struct device *d);

/* usb_hub.c */
struct device *hub_reach (struct device *hub, int address);     /* the device that answers at an address */
int hub_attach (struct device *hub, int port, struct device *d);
struct device *hub_child (struct device *hub, int port);

extern const struct kind kind_hub, kind_midi, kind_sound, kind_disk, kind_other;

#endif
