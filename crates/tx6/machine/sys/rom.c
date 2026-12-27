/* Native implementations of the ADSP-BF70x boot ROM's functions: the boot
   API, integer helpers, soft float, the libc subset and libm, and the data
   tables the firmware reads there.  The ROM itself is not available.  The boot
   functions are those of the hardware reference (chapter 36); the arithmetic
   follows what a chip's ROM returned for some thousand calls, as recorded by the emu-xy project's
   ROM model (MIT License, the emu-xy contributors), from which the rules for
   zeros, infinities and NaNs are taken.  */
#include "sim.h"
#include <math.h>

#define R(n) (sd->regs.r[n])
#define P(n) (sd->regs.p[n])
#define SPR  (sd->regs.sp)
#define RETS (sd->regs.rets)
#define SETPC(v) (sd->regs.pc = (v))

/* CC is bit 5 of ASTAT.  */
static void
set_cc (bfsim_t *sd, int on)
{
  sd->regs.astat = (sd->regs.astat & ~0x20u) | (on ? 0x20 : 0);
}

static float
f32 (uint32_t u)
{
  float f;
  memcpy (&f, &u, 4);
  return f;
}

static uint32_t
u32f (float f)
{
  uint32_t u;
  memcpy (&u, &f, 4);
  return u;
}

static void
ret (bfsim_t *sd)
{
  SETPC (RETS);
}

static void
ret32 (bfsim_t *sd, uint32_t v)
{
  R (0) = v;
  ret (sd);
}

static void
ret64 (bfsim_t *sd, uint64_t v)
{
  R (0) = (uint32_t)v;
  R (1) = (uint32_t)(v >> 32);
  ret (sd);
}

static uint64_t
arg64 (bfsim_t *sd, int lo, int hi)
{
  return ((uint64_t)R (hi) << 32) | R (lo);
}

/* Whether a function goes on through the memory: not after a halt, and not far
   where there is none.  The chip would raise an exception at the first byte.  */
static int
goes_on (bfsim_t *sd, uint64_t errors)
{
  return !sd->halted && sd->bus_errors - errors < 0x10000;
}

static void
rom_memcpy (bfsim_t *sd)
{
  const uint64_t errors = sd->bus_errors;
  uint32_t dst = R (0), src = R (1), n = R (2);
  uint8_t *d = bus_ram (sd, dst, n), *s = bus_ptr (sd, src, n);
  if (d && s)
    {
      memmove (d, s, n);
      bus_wrote (sd, dst, n);
    }
  else
    for (uint32_t i = 0; i < n && goes_on (sd, errors); i++)
      bus_write (sd, dst + i, bus_read (sd, src + i, 1), 1);
  ret32 (sd, dst);
}

static void
rom_memset (bfsim_t *sd)
{
  const uint64_t errors = sd->bus_errors;
  uint32_t dst = R (0), n = R (2);
  uint8_t v = R (1);
  uint8_t *d = bus_ram (sd, dst, n);
  if (d)
    {
      memset (d, v, n);
      bus_wrote (sd, dst, n);
    }
  else
    for (uint32_t i = 0; i < n && goes_on (sd, errors); i++)
      bus_write (sd, dst + i, v, 1);
  ret32 (sd, dst);
}

static void
rom_memchr (bfsim_t *sd)
{
  const uint64_t errors = sd->bus_errors;
  uint32_t p = R (0), n = R (2);
  uint8_t c = R (1);
  for (uint32_t i = 0; i < n && goes_on (sd, errors); i++)
    if (bus_read (sd, p + i, 1) == c)
      {
        ret32 (sd, p + i);
        return;
      }
  ret32 (sd, 0);
}

static void
rom_memcmp (bfsim_t *sd)
{
  const uint64_t errors = sd->bus_errors;
  uint32_t a = R (0), b = R (1), n = R (2);
  for (uint32_t i = 0; i < n && goes_on (sd, errors); i++)
    {
      int x = bus_read (sd, a + i, 1), y = bus_read (sd, b + i, 1);
      if (x != y)
        {
          ret32 (sd, (uint32_t)(x - y));
          return;
        }
    }
  ret32 (sd, 0);
}

static void
rom_strcat (bfsim_t *sd)
{
  uint32_t dst = R (0), src = R (1);
  uint32_t d = dst + bus_strlen (sd, dst);
  uint32_t i = 0;
  uint8_t c;
  do
    {
      c = bus_read (sd, src + i, 1);
      bus_write (sd, d + i, c, 1);
      i++;
    }
  while (c);
  ret32 (sd, dst);
}

static void
rom_strchr (bfsim_t *sd)
{
  uint32_t s = R (0);
  uint8_t c = R (1);
  for (;;)
    {
      uint8_t x = bus_read (sd, s, 1);
      if (x == c)
        {
          ret32 (sd, s);
          return;
        }
      if (!x)
        break;
      s++;
    }
  ret32 (sd, 0);
}

static void
rom_strrchr (bfsim_t *sd)
{
  uint32_t s = R (0), last = 0;
  uint8_t c = R (1);
  for (;;)
    {
      uint8_t x = bus_read (sd, s, 1);
      if (x == c)
        last = s;
      if (!x)
        break;
      s++;
    }
  ret32 (sd, last);
}

static void
rom_strcmp (bfsim_t *sd)
{
  uint32_t a = R (0), b = R (1);
  for (;;)
    {
      int x = bus_read (sd, a++, 1), y = bus_read (sd, b++, 1);
      if (x != y || !x)
        {
          ret32 (sd, (uint32_t)(x - y));
          return;
        }
    }
}

static void
rom_strncmp (bfsim_t *sd)
{
  uint32_t a = R (0), b = R (1), n = R (2);
  while (n--)
    {
      int x = bus_read (sd, a++, 1), y = bus_read (sd, b++, 1);
      if (x != y || !x)
        {
          ret32 (sd, (uint32_t)(x - y));
          return;
        }
    }
  ret32 (sd, 0);
}

static void
rom_strcpy (bfsim_t *sd)
{
  uint32_t dst = R (0), src = R (1), i = 0;
  uint8_t c;
  do
    {
      c = bus_read (sd, src + i, 1);
      bus_write (sd, dst + i, c, 1);
      i++;
    }
  while (c);
  ret32 (sd, dst);
}

static void
rom_strncpy (bfsim_t *sd)
{
  const uint64_t errors = sd->bus_errors;
  uint32_t dst = R (0), src = R (1), n = R (2), i = 0;
  int done = 0;
  for (i = 0; i < n && goes_on (sd, errors); i++)
    {
      uint8_t c = done ? 0 : bus_read (sd, src + i, 1);
      if (!c)
        done = 1;
      bus_write (sd, dst + i, c, 1);
    }
  ret32 (sd, dst);
}

static void
rom_strstr (bfsim_t *sd)
{
  uint32_t s = R (0), needle = R (1), n = bus_strlen (sd, needle), end = s + bus_strlen (sd, s), i;
  for (; s + n <= end; s++)
    {
      for (i = 0; i < n && bus_read (sd, s + i, 1) == bus_read (sd, needle + i, 1); i++)
        ;
      if (i == n)
        {
          ret32 (sd, s);
          return;
        }
    }
  ret32 (sd, 0);
}

/* How many bytes of s are (in = 1) or are not (in = 0) of the set, up to the
   first that differs.  */
static uint32_t
str_span (bfsim_t *sd, uint32_t s, uint32_t set, int in)
{
  uint8_t member[256] = { 0 }, c;
  uint32_t n = 0;
  while ((c = bus_read (sd, set++, 1)))
    member[c] = 1;
  while ((c = bus_read (sd, s + n, 1)) && member[c] == in)
    n++;
  return n;
}

static void rom_strspn (bfsim_t *sd) { ret32 (sd, str_span (sd, R (0), R (1), 1)); }
static void rom_strcspn (bfsim_t *sd) { ret32 (sd, str_span (sd, R (0), R (1), 0)); }

static void
rom_strpbrk (bfsim_t *sd)
{
  uint32_t p = R (0) + str_span (sd, R (0), R (1), 0);
  ret32 (sd, bus_read (sd, p, 1) ? p : 0);
}

/* ---- integer helpers ----
   The answers for a divisor of 0, the remainders and the shifts by a signed
   count are what a chip's ROM gives.  */

static uint64_t
top_bit (uint64_t v)
{
  return 1ull << (63 - __builtin_clzll (v));
}

/* m / 0, unsigned: the remainder is m's lowest bit.  */
static uint64_t
div0 (uint64_t m, uint64_t *rem)
{
  uint64_t below;
  *rem = m < 2 ? 0 : m & 1;
  if (m < 2)
    return m == 0;
  below = top_bit (m) - 1;
  return m >> 32 ? below << 1 | 1 : (~m & below) >> 1;
}

/* a / 0 of the signed 32-bit divisions; zero is the quotient of 0 / 0.  */
static uint32_t
idiv0 (uint32_t a, uint32_t zero, uint32_t *rem)
{
  uint32_t m = a >> 31 ? 0u - a : a, top, q;
  *rem = 0;
  if (!a)
    return zero;
  top = (uint32_t)top_bit (m);
  q = (top | (~m & (top - 1)) >> 1) & 0x7fffffff;
  *rem = a >> 31 ? 0u - (m & 1) : m & 1;
  return a >> 31 ? 0u - q : q;
}

static uint32_t
idiv (uint32_t a, uint32_t b, uint32_t zero, uint32_t *rem)
{
  if (!b)
    return idiv0 (a, zero, rem);
  if (b == 0xffffffff)
    {
      *rem = 0;
      return 0u - a;
    }
  *rem = (uint32_t)((int32_t)a % (int32_t)b);
  return (uint32_t)((int32_t)a / (int32_t)b);
}

static uint64_t
udiv (uint64_t a, uint64_t b, uint64_t *rem)
{
  if (!b)
    return div0 (a, rem);
  *rem = a % b;
  return a / b;
}

static void rom_i32_div (bfsim_t *sd)
{
  uint32_t r;
  ret32 (sd, idiv (R (0), R (1), 1, &r));
}

static void rom_i32_mod (bfsim_t *sd)
{
  uint32_t r;
  idiv (R (0), R (1), 1, &r);
  ret32 (sd, r);
}

static void rom_i32_divmod (bfsim_t *sd)
{
  uint32_t r, q = idiv (R (0), R (1), 0x80000000, &r);
  R (1) = r;
  ret32 (sd, q);
}

static void rom_u32_div (bfsim_t *sd)
{
  uint64_t r;
  ret32 (sd, (uint32_t)udiv (R (0), R (1), &r));
}

static void rom_u32_mod (bfsim_t *sd)
{
  uint64_t r;
  udiv (R (0), R (1), &r);
  ret32 (sd, (uint32_t)r);
}

static void rom_u32_divmod (bfsim_t *sd)
{
  uint64_t r, q = udiv (R (0), R (1), &r);
  R (1) = (uint32_t)r;
  ret32 (sd, (uint32_t)q);
}

/* The 64-bit divisions leave the remainder in R3:R2.  */
static void
ret_divmod64 (bfsim_t *sd, uint64_t q, uint64_t r)
{
  R (2) = (uint32_t)r;
  R (3) = (uint32_t)(r >> 32);
  ret64 (sd, q);
}

static void rom_u64_div (bfsim_t *sd)
{
  uint64_t r, q = udiv (arg64 (sd, 0, 1), arg64 (sd, 2, 3), &r);
  ret_divmod64 (sd, q, r);
}

static void rom_i64_div (bfsim_t *sd)
{
  uint64_t a = arg64 (sd, 0, 1), b = arg64 (sd, 2, 3), q, r;
  if (b == ~0ull)
    ret_divmod64 (sd, 0ull - a, 0);
  else if (b)
    ret_divmod64 (sd, (uint64_t)((int64_t)a / (int64_t)b), (uint64_t)((int64_t)a % (int64_t)b));
  else
    {
      q = div0 (a >> 63 ? 0ull - a : a, &r);
      ret_divmod64 (sd, a >> 63 ? 0ull - q : q, a >> 63 ? 0ull - r : r);
    }
}

static void rom_i64_mul (bfsim_t *sd)
{
  ret64 (sd, arg64 (sd, 0, 1) * arg64 (sd, 2, 3));
}

/* R1:R0 shifted left by R2, a negative count shifts right.  */
static void rom_i64_lshift (bfsim_t *sd)
{
  uint64_t a = arg64 (sd, 0, 1);
  int32_t n = (int32_t)R (2);
  ret64 (sd, n > 63 || n < -63 ? 0 : n >= 0 ? a << n : a >> -n);
}

static void rom_i64_ashift (bfsim_t *sd)
{
  uint64_t a = arg64 (sd, 0, 1);
  int32_t n = (int32_t)R (2);
  ret64 (sd, n > 63 ? 0 : n >= 0 ? a << n : (uint64_t)((int64_t)a >> (n < -63 ? 63 : -n)));
}

/* The multiplier and shift that divide by R0 without a division (Granlund and
   Montgomery): R1 = ceil (log2 d), R0 = floor (2^32 (2^R1 - d) / d) + 1.  */
static void rom_u32_recip (bfsim_t *sd)
{
  uint32_t d = R (0), l = d > 1 ? 32 - __builtin_clz (d - 1) : 0;
  R (1) = d ? l : 0xffffffff;
  ret32 (sd, d ? (uint32_t)(((((unsigned __int128)1 << l) - d) << 32) / d + 1) : 2);
}

/* The same for signed numbers: R0 = 1 + floor (2^(31 + l) / |d|) - 2^32,
   R1 = l - 1.  */
static void rom_i32_recip (bfsim_t *sd)
{
  uint32_t d = R (0), m = d >> 31 ? 0u - d : d, l = m > 1 ? 32 - __builtin_clz (m - 1) : 0;
  if (l < 1)
    l = 1;
  R (1) = d ? l - 1 : 0;
  ret32 (sd, d ? (uint32_t)((1ull << (31 + l)) / m + 1) : 0);
}

/* ---- soft float (IEEE single) ----
   Numbers behave as the standard says (but see the division); infinities and
   NaNs as a chip's ROM was seen to treat them.  */

#define F_SIGN 0x80000000u
#define F_INF 0x7f800000u
#define F_NAN 0x7fc00000u       /* what the library functions return */
#define F_INVALID 0xffffffffu   /* what the arithmetic returns: 0 / 0, inf - inf */

static int f_special (uint32_t b) { return (b & F_INF) == F_INF; }
static int f_isnan (uint32_t b) { return (b & ~F_SIGN) > F_INF; }

static uint32_t
fadd (uint32_t a, uint32_t b)
{
  uint32_t ma = a & ~F_SIGN, mb = b & ~F_SIGN;
  if (f_special (a) || f_special (b))
    return ma > mb || a == b ? a : mb > ma ? b : F_INVALID;
  return u32f (f32 (a) + f32 (b));
}

static uint32_t
fmul (uint32_t a, uint32_t b)
{
  uint32_t sign = (a ^ b) & F_SIGN;
  if (f_special (a))
    return !(b & ~F_SIGN) || f_isnan (b) ? F_INVALID : (a & ~F_SIGN) | sign;
  if (f_special (b))
    return !(a & ~F_SIGN) ? F_INVALID : (b & ~F_SIGN) | sign;
  return u32f (f32 (a) * f32 (b));
}

/* A subnormal operand is read with the hidden bit of a normal one, and a
   result below the smallest normal number is a zero.  */
static double
f_widen (uint32_t b)
{
  return ldexp ((b & 0x7fffff) | 0x800000, (int)(b >> 23 & 0xff) - 150);
}

static uint32_t
fdiv (uint32_t a, uint32_t b)
{
  float x = f32 (a), y = f32 (b), q = x / y;
  double w;
  if (f_isnan (a) || f_isnan (b) || q != q)
    return F_INVALID;
  if (x == 0 || y == 0 || f_special (a) || f_special (b) || fabsf (y) == 1)
    return u32f (q);
  w = f_widen (a) / f_widen (b);
  return ((a ^ b) & F_SIGN) | (w < 0x1p-126 ? 0 : u32f ((float)w));
}

static void rom_fadd (bfsim_t *sd) { ret32 (sd, fadd (R (0), R (1))); }
static void rom_fsub (bfsim_t *sd) { ret32 (sd, fadd (R (0), R (1) ^ F_SIGN)); }
static void rom_fmul (bfsim_t *sd) { ret32 (sd, fmul (R (0), R (1))); }
static void rom_fdiv (bfsim_t *sd) { ret32 (sd, fdiv (R (0), R (1))); }
static void rom_i2f (bfsim_t *sd) { ret32 (sd, u32f ((float)(int32_t)R (0))); }
static void rom_u2f (bfsim_t *sd) { ret32 (sd, u32f ((float)R (0))); }
static void rom_u642f (bfsim_t *sd) { ret32 (sd, u32f ((float)arg64 (sd, 0, 1))); }
static void rom_i642f (bfsim_t *sd) { ret32 (sd, u32f ((float)(int64_t)arg64 (sd, 0, 1))); }

/* x * 2^bits, truncated and saturated; a NaN counts as an infinity.  */
static uint32_t
f_fixed (uint32_t a, int bits, int32_t max)
{
  double v = f_isnan (a) ? (a & F_SIGN ? -INFINITY : INFINITY) : ldexp (f32 (a), bits);
  if (v >= max)
    return (uint32_t)max;
  if (v <= -(double)max - 1)
    return (uint32_t)(-max - 1);
  return (uint32_t)(int32_t)v;
}

static void rom_f2i (bfsim_t *sd) { ret32 (sd, f_fixed (R (0), 0, 0x7fffffff)); }
static void rom_f2fr32 (bfsim_t *sd) { ret32 (sd, f_fixed (R (0), 31, 0x7fffffff)); }
static void rom_f2fr16 (bfsim_t *sd) { ret32 (sd, f_fixed (R (0), 15, 0x7fff)); }

/* The sign is ignored (-1.0 gives 1), and the significand is shifted by a
   count of 6 bits, so from 2^55 on it goes right instead of left.  */
static void rom_f2u (bfsim_t *sd)
{
  uint32_t a = R (0), v = 0;
  int e = (int)(a >> 23 & 0xff) - 150, n = (int32_t)((uint32_t)e << 26) >> 26;
  uint64_t m = (a & 0x7fffff) | 0x800000;
  if (f_special (a))
    v = a == F_INF ? 0xffffffff : 0;
  else if (fabsf (f32 (a)) >= 1)
    v = (uint32_t)(e < 0 ? m >> -e : n < 0 ? m >> -n : m << n);
  ret32 (sd, v);
}

/* Compare helpers return their result in CC.  */
static void rom_fcmp_ge (bfsim_t *sd)
{
  set_cc (sd, f32 (R (0)) >= f32 (R (1)));
  ret (sd);
}

static void rom_fcmp_lt (bfsim_t *sd)
{
  set_cc (sd, f32 (R (0)) < f32 (R (1)));
  ret (sd);
}

/* float to long double, which has 64 bits */
static void rom_f2d (bfsim_t *sd)
{
  uint32_t a = R (0);
  double d = f32 (a);
  uint64_t v;
  memcpy (&v, &d, 8);
  if (f_isnan (a))
    v = (uint64_t)((a & F_SIGN) | 0x7ff00000 | (a & 0xfffff)) << 32 | (uint32_t)(a << 9);
  ret64 (sd, v);
}

/* Dinkumware's helpers on the float at R0. Its class: 2 NaN, 1 infinity,
   0 zero, -1 a number, -2 a subnormal one.  */
static int
f_class (uint32_t a)
{
  if (f_special (a))
    return f_isnan (a) ? 2 : 1;
  return !(a & ~F_SIGN) ? 0 : a & F_INF ? -1 : -2;
}

static void rom_fclass (bfsim_t *sd)
{
  ret32 (sd, (uint32_t)f_class (bus_read (sd, R (0), 4)));
}

/* fscale (float *, long): times 2^R1 */
static void rom_fdscale (bfsim_t *sd)
{
  uint32_t a = bus_read (sd, R (0), 4), v;
  int32_t n = (int32_t)R (1);
  int c = f_class (a);
  if (c < 0)
    {
      v = u32f ((float)ldexp (f32 (a), n > 400 ? 400 : n < -400 ? -400 : n));
      bus_write (sd, R (0), v, 4);
      c = f_class (v) < 0 ? -1 : f_class (v);
    }
  ret32 (sd, (uint32_t)c);
}

/* fnormal (unsigned short *): a subnormal's fraction shifted up to its hidden
   bit; returns the exponent it then has.  */
static void rom_fdnorm (bfsim_t *sd)
{
  uint32_t a = bus_read (sd, R (0), 4), m = a & 0x7fffff;
  int n = m ? __builtin_clz (m) - 8 : 0;
  bus_write (sd, R (0), (a & F_SIGN) | ((m << n) & 0x7fffff), 4);
  ret32 (sd, (uint32_t)(1 - n));
}

/* ---- libm ----
   Evaluated in double precision and rounded once. The chip's own results
   differ from these by up to 3 units of the last place (but floorf, modff and
   frexpf are exact).  */

static void
ret_float (bfsim_t *sd, double v)
{
  ret32 (sd, v != v ? F_NAN : u32f ((float)v));
}

static void rom_sinf (bfsim_t *sd) { ret_float (sd, sin (f32 (R (0)))); }
static void rom_cosf (bfsim_t *sd) { ret_float (sd, cos (f32 (R (0)))); }
static void rom_tanf (bfsim_t *sd) { ret_float (sd, tan (f32 (R (0)))); }
static void rom_asinf (bfsim_t *sd) { ret_float (sd, asin (f32 (R (0)))); }
static void rom_atanf (bfsim_t *sd) { ret_float (sd, atan (f32 (R (0)))); }
static void rom_atan2f (bfsim_t *sd) { ret_float (sd, atan2 (f32 (R (0)), f32 (R (1)))); }
static void rom_expf (bfsim_t *sd) { ret_float (sd, exp (f32 (R (0)))); }
static void rom_logf (bfsim_t *sd) { ret_float (sd, log (f32 (R (0)))); }
static void rom_log10f (bfsim_t *sd) { ret_float (sd, log10 (f32 (R (0)))); }
static void rom_sqrtf (bfsim_t *sd) { ret_float (sd, sqrtf (f32 (R (0)))); }
static void rom_fmodf (bfsim_t *sd) { ret_float (sd, fmodf (f32 (R (0)), f32 (R (1)))); }
/* a zero of either sign gives +0 */
static void rom_floorf (bfsim_t *sd) { ret_float (sd, R (0) == F_SIGN ? 0 : floorf (f32 (R (0)))); }

static void rom_modff (bfsim_t *sd)
{
  float ip, fr = modff (f32 (R (0)), &ip);
  bus_write (sd, R (1), fr != fr ? F_NAN : u32f (ip), 4);
  ret_float (sd, fr);
}

static void rom_frexpf (bfsim_t *sd)
{
  int e = 0;
  float m = f_special (R (0)) ? f32 (R (0)) : frexpf (f32 (R (0)), &e);
  bus_write (sd, R (1), (uint32_t)e, 4);
  ret_float (sd, m);
}

/* ---- compiler switch helper: JUMP.A target, P0 = {n, values[n], default, targets[n]}, R0 = key ---- */
static void rom_switch (bfsim_t *sd)
{
  uint32_t tab = P (0), key = R (0);
  uint32_t n = bus_read (sd, tab, 4);
  uint32_t i;
  uint32_t target = bus_read (sd, tab + 4 + n * 4, 4);
  if (n > 4096)
    {
      sim_log (sd, "ROM switch helper: implausible table at %08x (n=%u)", tab, n);
      sim_halt (sd, "bad switch table");
      return;
    }
  for (i = 0; i < n; i++)
    if (bus_read (sd, tab + 4 + i * 4, 4) == key)
      {
        target = bus_read (sd, tab + 8 + n * 4 + i * 4, 4);
        break;
      }
  SETPC (target);
}

/* ---- boot API ---- */

static void rom_boot (bfsim_t *sd)
{
  uint32_t src = R (0), flags = R (1), blocks = R (2);
  sim_log (sd, "rom_Boot(src=%08x flags=%x blocks=%u) -> flash offset %06x", src, flags, blocks,
           src - XIP_BASE);
  if (src < XIP_BASE || src >= XIP_BASE + XIP_SIZE)
    {
      sim_halt (sd, "a boot from elsewhere than the flash");
      return;
    }
  loader_boot (sd, src - XIP_BASE);
}

/* OTP contents are per device; return plausible values.  */
static const char otp_serial[] = "TESTUNIT0000000000";

static void rom_otp_get (bfsim_t *sd)
{
  uint32_t field = R (0), buf = R (1);
  sim_log (sd, "rom_otp_get(field=%u, buf=%08x)", field, buf);
  switch (field)
    {
    case 1:
      bus_write_block (sd, buf, otp_serial, 19);
      break;
    case 0xe:
      bus_fill (sd, buf, 0, 0x20);     /* no secure-boot key programmed */
      break;
    case 3: case 4: case 5: case 6:
      bus_fill (sd, buf, 0, 16);
      break;
    default:
      bus_fill (sd, buf, 0, 16);
      break;
    }
  ret32 (sd, 1);
}

static void rom_otp_read (bfsim_t *sd)
{
  uint32_t item = R (0), buf = R (1);
  sim_log (sd, "rom_otp_read(item=%#x, buf=%08x)", item, buf);
  if (item == 0x13)
    {
      static const uint8_t uid[16] = { 0x54, 0x58, 0x36, 0x45, 0x4d, 0x55, 0x00, 0x01,
                                       0x00, 0x00, 0x00, 0x00, 0xde, 0xad, 0xbe, 0xef };
      bus_write_block (sd, buf, uid, 16);
    }
  else
    bus_fill (sd, buf, 0, 16);
  ret32 (sd, 0);
}

static void rom_otp_init (bfsim_t *sd)
{
  ret32 (sd, 0);
}

struct romfn
{
  uint32_t addr;
  const char *name;
  void (*fn) (bfsim_t *sd);
  int plain;                    /* it only reads and writes R0 to R3 */
};

static const struct romfn romfns[] =
{
  { 0x0400000c, "adi_rom_Boot", rom_boot },
  { 0x04000048, "adi_rom_otp_get", rom_otp_get },
  { 0x0400004c, "rom_otp_read", rom_otp_read },
  { 0x04000054, "otp_init", rom_otp_init },
  { 0x04010d54, "asinf", rom_asinf, 1 },
  { 0x04011354, "atan2f", rom_atan2f, 1 },
  { 0x04011830, "atanf", rom_atanf, 1 },
  { 0x04015188, "cosf", rom_cosf, 1 },
  { 0x04016a40, "expf", rom_expf, 1 },
  { 0x040175a4, "floorf", rom_floorf, 1 },
  { 0x04017760, "fmodf", rom_fmodf, 1 },
  { 0x04017868, "frexpf", rom_frexpf },
  { 0x0401a450, "log10f", rom_log10f, 1 },
  { 0x0401a76c, "logf", rom_logf, 1 },
  { 0x0401adec, "modff", rom_modff },
  { 0x0401cfb8, "sinf", rom_sinf, 1 },
  { 0x0401d7e0, "sqrtf", rom_sqrtf, 1 },
  { 0x0401dc0c, "tanf", rom_tanf, 1 },
  { 0x040201c4, "memcpy", rom_memcpy },
  { 0x04020218, "memmove", rom_memcpy },
  { 0x040204ec, "i64_ashift", rom_i64_ashift, 1 },
  { 0x0402058c, "i32_div", rom_i32_div, 1 },
  { 0x04020610, "u32_div", rom_u32_div, 1 },
  { 0x04020860, "i32_recip", rom_i32_recip, 1 },
  { 0x04020920, "u32_recip", rom_u32_recip, 1 },
  { 0x04020a70, "i32_divmod", rom_i32_divmod, 1 },
  { 0x04020b22, "i64_div", rom_i64_div, 1 },
  { 0x04020b84, "u32_divmod", rom_u32_divmod, 1 },
  { 0x04020c02, "u64_div", rom_u64_div, 1 },
  { 0x04020f84, "f2d", rom_f2d, 1 },
  { 0x04020fd8, "f2i", rom_f2i, 1 },
  { 0x0402101c, "f2u", rom_f2u, 1 },
  { 0x040212cc, "f2fr32", rom_f2fr32, 1 },
  { 0x04021310, "f2fr16", rom_f2fr16, 1 },
  { 0x040216d8, "i642f", rom_i642f, 1 },
  { 0x0402173c, "u642f", rom_u642f, 1 },
  { 0x040217d0, "fcmp_ge", rom_fcmp_ge },
  { 0x040217fc, "fcmp_lt", rom_fcmp_lt },
  { 0x04021854, "i2f", rom_i2f, 1 },
  { 0x040218a0, "u2f", rom_u2f, 1 },
  { 0x040218e0, "fsub", rom_fsub, 1 },
  { 0x040218e2, "fadd", rom_fadd, 1 },
  { 0x040219e4, "fdiv", rom_fdiv, 1 },
  { 0x04021ac0, "fmul", rom_fmul, 1 },
  { 0x04022340, "i64_lshift", rom_i64_lshift, 1 },
  { 0x040224a2, "i64_mul", rom_i64_mul, 1 },
  { 0x0402279c, "i32_mod", rom_i32_mod, 1 },
  { 0x0402287c, "u32_mod", rom_u32_mod, 1 },
  { 0x04022a84, "switch", rom_switch },
  { 0x04022e6c, "fclass", rom_fclass },
  { 0x04022ea8, "memset", rom_memset },
  { 0x04023048, "memchr", rom_memchr },
  { 0x04023068, "memcmp", rom_memcmp },
  { 0x040230c4, "memcpy", rom_memcpy },
  { 0x04023174, "strcat", rom_strcat },
  { 0x0402319c, "strchr", rom_strchr },
  { 0x040231b4, "strcmp", rom_strcmp },
  { 0x04023238, "strcpy", rom_strcpy },
  { 0x04023248, "strcspn", rom_strcspn },
  { 0x040232b4, "strncmp", rom_strncmp },
  { 0x040232e4, "strncpy", rom_strncpy },
  { 0x04023364, "strpbrk", rom_strpbrk },
  { 0x04023384, "strrchr", rom_strrchr },
  { 0x0402339c, "strspn", rom_strspn },
  { 0x040233c4, "strstr", rom_strstr },
  { 0x04023434, "fscale", rom_fdscale },
  { 0x04023564, "fnormal", rom_fdnorm },
};

enum { ROM_CYCLES = 20 };        /* a guess, for all of them */

static uint64_t rom_calls[sizeof romfns / sizeof romfns[0]];

static uint8_t entry_at[ROM_SIZE / 2];  /* the function at each address, from 1 */

/* A function that only calculates, for the fast core, which has the registers
   R at hand and goes on by itself.  The cycles it takes, or 0: rom_dispatch
   has to see to it.  */
int
rom_plain (bfsim_t *sd, uint32_t pc, uint32_t *r)
{
  const unsigned i = entry_at[(pc - ROM_BASE) / 2];
  if (!i || !romfns[i - 1].plain || sd->trace_rom)
    return 0;
  rom_calls[i - 1]++;
  memcpy (sd->regs.r, r, 4 * sizeof *r);
  romfns[i - 1].fn (sd);
  memcpy (r, sd->regs.r, 4 * sizeof *r);
  return ROM_CYCLES;
}

void
rom_dispatch (bfsim_t *sd, uint32_t pc)
{
  size_t i;
  for (i = 0; i < sizeof romfns / sizeof romfns[0]; i++)
    if (romfns[i].addr == pc)
      {
        rom_calls[i]++;
        if (sd->trace_rom)
          sim_log (sd, "ROM %s(R0=%08x R1=%08x R2=%08x R3=%08x) from %08x %s", romfns[i].name, R (0), R (1),
                   R (2), R (3), RETS, sym_str (sd, RETS));
        romfns[i].fn (sd);
        sd->cycles += ROM_CYCLES;
        return;
      }
  sim_log (sd, "jump into unknown ROM address %08x (RETS %08x %s)", pc, RETS, sym_str (sd, RETS));
  sim_halt (sd, "unknown ROM entry");
}

static void
rom_half (bfsim_t *sd, uint32_t addr, int v)
{
  sd->rom[addr - ROM_BASE] = v & 0xff;
  sd->rom[addr - ROM_BASE + 1] = v >> 8 & 0xff;
}

/* ROM data: the C library's tables _Ctype, _Tolower and _Toupper, of 257
   half words from EOF on, an infinity and a NaN.  */
void
rom_init (bfsim_t *sd)
{
  static const uint32_t inf = F_INF, nan = F_NAN;
  int c;
  size_t i;
  for (i = 0; i < sizeof romfns / sizeof romfns[0]; i++)
    entry_at[(romfns[i].addr - ROM_BASE) / 2] = i + 1;
  rom_half (sd, 0x04023DA8, 0);
  rom_half (sd, 0x04023FE4, -1);
  rom_half (sd, 0x040241E8, -1);
  for (c = 0; c < 256; c++)
    {
      int upper = c >= 'A' && c <= 'Z', lower = c >= 'a' && c <= 'z', v = 0;
      if (c < 32 || c == 127) v = (c >= 9 && c <= 13) ? 0x40 : 0x80;          /* a control character, white space or not */
      else if (c == ' ') v = 0x04;                                             /* the blank */
      else if (c >= '0' && c <= '9') v = 0x20 | 0x01;                          /* a digit, also a hexadecimal one */
      else if (upper) v = 0x02 | (c <= 'F' ? 0x01 : 0);                        /* upper case, some hexadecimal */
      else if (lower) v = 0x10 | (c <= 'f' ? 0x01 : 0);                        /* lower case, likewise */
      else if (c < 127) v = 0x08;                                              /* punctuation */
      rom_half (sd, 0x04023DAA + c * 2, v);
      rom_half (sd, 0x04023FE6 + c * 2, upper ? c + 32 : c);
      rom_half (sd, 0x040241EA + c * 2, lower ? c - 32 : c);
    }
  memcpy (sd->rom + 0x23FBC, &inf, 4);
  memcpy (sd->rom + 0x23FC4, &nan, 4);
}
