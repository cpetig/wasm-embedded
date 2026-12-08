#pragma once
/* Only declared: the module is integer-only, WAMR's float intrinsics are linked from libm
 * (compiler-builtins). */
#define NAN __builtin_nanf("")
#define INFINITY __builtin_inff()
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
#define signbit(x) __builtin_signbit(x)
#define isfinite(x) __builtin_isfinite(x)
double sqrt(double), floor(double), ceil(double), trunc(double), rint(double), fabs(double), fmin(double, double), fmax(double, double), copysign(double, double), pow(double, double), scalbn(double, int);
float sqrtf(float), floorf(float), ceilf(float), truncf(float), rintf(float), fabsf(float), fminf(float, float), fmaxf(float, float), copysignf(float, float);
