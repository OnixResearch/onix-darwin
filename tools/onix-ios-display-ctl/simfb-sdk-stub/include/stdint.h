/* SPDX-License-Identifier: Apache-2.0
 * Clean-room Darwin arm64 iOS Simulator <stdint.h> stub for simfb cross-compilation.
 * Zero Apple SDK files or proprietary headers.
 */
#pragma once
typedef signed char int8_t;
typedef unsigned char uint8_t;
typedef short int16_t;
typedef unsigned short uint16_t;
typedef int int32_t;
typedef unsigned int uint32_t;
typedef long long int64_t;
typedef unsigned long long uint64_t;
typedef long intptr_t;
typedef unsigned long uintptr_t;
typedef unsigned long size_t;
typedef long ssize_t;
typedef long ptrdiff_t;

_Static_assert(sizeof(int8_t) == 1, "Darwin arm64 int8_t");
_Static_assert(sizeof(uint32_t) == 4, "Darwin arm64 uint32_t");
_Static_assert(sizeof(uint64_t) == 8, "Darwin arm64 uint64_t");
_Static_assert(sizeof(size_t) == 8, "Darwin arm64 size_t");
_Static_assert(sizeof(void *) == 8, "Darwin arm64 pointer");
