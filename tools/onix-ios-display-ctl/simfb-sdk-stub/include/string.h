/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
void *memset(void *b, int c, size_t len);
void *memcpy(void *dst, const void *src, size_t n);
void *memmove(void *dst, const void *src, size_t len);
int memcmp(const void *s1, const void *s2, size_t n);
size_t strlen(const char *s);
int strcmp(const char *s1, const char *s2);
char *strchr(const char *s, int c);
char *strstr(const char *haystack, const char *needle);
char *strdup(const char *s1);
char *strerror(int errnum);
