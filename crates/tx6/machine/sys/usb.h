/* The USB cable: what the controller (usb.c) and the host (usb_host.c) see of
   each other, one transaction at a time.  */
#ifndef BF_USB_H
#define BF_USB_H

#include "sim.h"

/* The answer to a token.  */
enum usb_answer { USB_SILENT, USB_ACK, USB_NAK, USB_STALL };

struct usb_packet
{
  uint8_t data[1024];
  int len;
  int more;                     /* high bandwidth: another piece in the same microframe */
};

/* usb.c: the device's end.  Nothing answers but the address it was given.  */
void usb_cable (bfsim_t *sd, int in);
int usb_attached (bfsim_t *sd);                 /* the pull-up is on, with a cable in */
int usb_wants_high_speed (bfsim_t *sd);
void usb_bus_reset (bfsim_t *sd, int high_speed);
void usb_bus_suspend (bfsim_t *sd, int suspended);
enum usb_answer usb_token_setup (bfsim_t *sd, int addr, const uint8_t setup[8]);
enum usb_answer usb_token_in (bfsim_t *sd, int addr, int ep, struct usb_packet *p);
int usb_would_nak (bfsim_t *sd, int addr, int ep);      /* usb_token_in would, and change nothing */
enum usb_answer usb_token_out (bfsim_t *sd, int addr, int ep, const struct usb_packet *p);

/* usb.c, the unit as the host: the device at its port */
void usb_port (bfsim_t *sd, int in);
void usb_port_overload (bfsim_t *sd);
void usb_device_changed (bfsim_t *sd);          /* a device that was busy may answer now */

/* usb_device.c: that device, and those behind it when it is a hub */
enum usb_token { USB_SETUP, USB_IN, USB_OUT };
struct usb_target { int address, hub, port, ep, iso; }; /* the hub and port of a slower device */
int usb_device_high (void);
void usb_device_reset (bfsim_t *sd, int high_speed);
/* The toggle is the host's, and the device's after IN.  */
enum usb_answer usb_device_token (bfsim_t *sd, enum usb_token what, const struct usb_target *to, int *toggle,
                                  struct usb_packet *p);
int usb_device_check (int argc, char **argv);
void usb_device_request (bfsim_t *sd, int argc, char **argv);
void usb_device_end (void);

/* usb_host.c */
int usb_midi_events (const uint8_t *m, int len, uint8_t *out);  /* a stream as packets of 4 bytes */
uint8_t *usb_bytes_of (int argc, char **argv, int *len);        /* hexadecimal words, or @FILE */
void usb_host_changed (bfsim_t *sd);            /* the device may answer differently now */
int usb_host_check (int argc, char **argv);     /* whether a script's words make a request */
void usb_host_request (bfsim_t *sd, int argc, char **argv);
/* MIDI for and from a program outside, as bytes.  */
void usb_midi_give (bfsim_t *sd, const uint8_t *bytes, unsigned n);
unsigned usb_midi_take (uint8_t *bytes, unsigned most);

/* Between usb_host.c and what it drives.  All of it runs in the host's own
   thread; a call returns when the device has answered.  Below 0:  */
enum { USB_STALLED = -1, USB_TIMEOUT = -2, USB_GONE = -3 };
int usb_control (const uint8_t setup[8], uint8_t *data);      /* bytes of the data stage */
int usb_bulk_out (int ep, const uint8_t *data, int len, int timeout_ms);
int usb_bulk_in (int ep, uint8_t *data, int len, int timeout_ms);   /* ends with a short packet */
int usb_clear_halt (int address);
void usb_sleep (uint64_t time);
uint64_t usb_now (void);
int usb_has_disk (void);
void usb_say (const char *fmt, ...) PRINTF_LIKE (1, 2);  /* to the event log */
void usb_say_hex (const char *head, const uint8_t *p, int n);

/* usb_disk.c: a mass storage device and the FAT volume on it */
void disk_start (int interface, int in, int out);
void disk_idle (void);                          /* asks now and then whether the medium is there */
int disk_check (int argc, char **argv);
void disk_request (int argc, char **argv);

/* A phone in the place of the computer or of the device.  A program may bring
   one along; without one the words `phone` of a script are not understood.  */
struct kind;
struct usb_phone
{
  void (*start) (int in, int out);              /* the endpoints of the unit's interface for it */
  int (*listens) (void);                        /* the endpoint to listen at, 0 when the computer is no phone */
  void (*take) (const uint8_t *data, int n);
  int (*check) (int argc, char **argv);
  void (*request) (int argc, char **argv);
  const struct kind *device;                    /* usb_device.h */
};
extern const struct usb_phone *usb_phone;

/* usb_audio.c: the isochronous streams of an audio class 1 device */
void usb_audio_configured (bfsim_t *sd, int address, int high, const uint8_t *config, int len);
int usb_audio_check (int argc, char **argv);
void usb_audio_request (int argc, char **argv);
void usb_audio_end (void);                      /* the emulator ends: closes the recording */

#endif
