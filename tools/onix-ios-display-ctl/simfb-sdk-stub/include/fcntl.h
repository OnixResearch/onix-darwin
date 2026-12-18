/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
#define O_RDONLY 0x0000
#define O_WRONLY 0x0001
#define O_RDWR   0x0002
#define O_CREAT  0x0200
#define O_TRUNC  0x0400
int open(const char *path, int oflag, ...);
