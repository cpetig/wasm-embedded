#pragma once
/* Only the type is needed (wasm-rt.h embeds a jmp_buf); nothing ever calls setjmp here, traps do not return. */
typedef int jmp_buf[1];
