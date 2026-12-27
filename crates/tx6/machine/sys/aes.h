/* What every user of AES needs: its box and the arithmetic below it.  */
#ifndef AES_H
#define AES_H
#include <stdint.h>

extern uint8_t aes_box[256], aes_box_back[256];

void aes_make_boxes (void);                     /* the first time only */
uint8_t aes_times (uint8_t a, uint8_t b);       /* in the field of the bytes */

#endif
