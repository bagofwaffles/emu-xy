/* The box of AES as FIPS-197 defines it (5.1.1): of a byte its inverse in the
   field with x^8 + x^4 + x^3 + x + 1, then each bit the sum of five of the
   inverse's bits and one of the constant 0x63.  */
#include "aes.h"

uint8_t aes_box[256], aes_box_back[256];

uint8_t
aes_times (uint8_t a, uint8_t b)
{
  uint8_t sum = 0;
  for (; b; b >>= 1)
    {
      if (b & 1)
        sum ^= a;
      a = (uint8_t)(a << 1 ^ (a >> 7) * 0x1b);
    }
  return sum;
}

static uint8_t
inverse_of (uint8_t a)
{
  int b;
  for (b = 1; b < 256; b++)
    if (aes_times (a, (uint8_t)b) == 1)
      return (uint8_t)b;
  return 0;                     /* only 0 has none */
}

void
aes_make_boxes (void)
{
  int a, bit;
  if (aes_box[0])
    return;
  for (a = 0; a < 256; a++)
    {
      const uint8_t inverse = inverse_of ((uint8_t)a);
      uint8_t s = 0x63;
      for (bit = 0; bit < 8; bit++)
        {
          static const int others[5] = { 0, 4, 5, 6, 7 };
          int k, sum = 0;
          for (k = 0; k < 5; k++)
            sum ^= inverse >> (bit + others[k]) % 8;
          s ^= (uint8_t)((sum & 1) << bit);
        }
      aes_box[a] = s;
      aes_box_back[s] = (uint8_t)a;
    }
}
