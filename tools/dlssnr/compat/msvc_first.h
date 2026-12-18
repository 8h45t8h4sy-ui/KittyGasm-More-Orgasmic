// MSVC: windows.h defines near/far as empty macros, which breaks variables of those names.
// FAR/NEAR (used by later SDK headers) are pointed straight at nothing instead of at near/far.
#pragma once
#include <windows.h>
#undef near
#undef far
#undef FAR
#undef NEAR
#define FAR
#define NEAR
