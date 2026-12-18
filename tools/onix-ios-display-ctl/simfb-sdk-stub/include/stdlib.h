/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
char *getenv(const char *name);
long strtol(const char *nptr, char **endptr, int base);
double strtod(const char *nptr, char **endptr);
int atoi(const char *nptr);
long atol(const char *nptr);
double atof(const char *nptr);
void free(void *ptr);
