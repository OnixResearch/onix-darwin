/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
typedef int pid_t;
typedef long long off_t;
typedef uint32_t useconds_t;
pid_t getpid(void);
int close(int fd);
ssize_t read(int fd, void *buf, size_t count);
ssize_t write(int fd, const void *buf, size_t count);
int ftruncate(int fd, off_t length);
int unlink(const char *path);
int rename(const char *oldpath, const char *newpath);
int usleep(useconds_t usec);
