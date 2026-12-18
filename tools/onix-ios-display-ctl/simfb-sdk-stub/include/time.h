/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stdint.h>
typedef long time_t;
struct timespec {
    time_t tv_sec;
    long tv_nsec;
};
_Static_assert(sizeof(struct timespec) == 16, "Darwin arm64 timespec");
typedef enum { CLOCK_REALTIME = 0 } clockid_t;
int clock_gettime(clockid_t clk_id, struct timespec *tp);
