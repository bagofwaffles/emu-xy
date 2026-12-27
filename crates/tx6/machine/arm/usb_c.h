/* The port controller at the Nordic's I2C bus and what is plugged into the
   USB-C socket (usb_c.c).  */
#ifndef USB_C_H
#define USB_C_H
#include <stdint.h>

struct nrf;
void usb_c_make (struct nrf *n);
uint8_t usb_c_read (uint8_t reg);
void usb_c_write (uint8_t reg, uint8_t v);
void usb_c_boost (int on);                              /* the charger's 5 V for the socket */
/* The script's words behind "typec"; n NULL: only whether they are right.  */
int usb_c_script (struct nrf *n, int count, char **w);

#endif
