/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
#include <unistd.h>
#define PROT_READ  0x01
#define PROT_WRITE 0x02
#define MAP_SHARED 0x0001
#define MAP_FAILED ((void *)-1)
void *mmap(void *addr, size_t len, int prot, int flags, int fd, off_t offset);
int munmap(void *addr, size_t len);
