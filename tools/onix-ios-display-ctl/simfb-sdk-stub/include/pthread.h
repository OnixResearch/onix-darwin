/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <time.h>
#define _PTHREAD_MUTEX_SIG_init 0x32AAABA7
#define _PTHREAD_COND_SIG_init  0x3CB0B1BB
typedef struct {
    long __sig;
    char __opaque[56];
} pthread_mutex_t;
typedef struct {
    long __sig;
    char __opaque[40];
} pthread_cond_t;
_Static_assert(sizeof(pthread_mutex_t) == 64, "Darwin arm64 pthread_mutex_t");
_Static_assert(sizeof(pthread_cond_t) == 48, "Darwin arm64 pthread_cond_t");
typedef struct _opaque_pthread_t *pthread_t;
typedef struct _opaque_pthread_attr_t pthread_attr_t;
#define PTHREAD_MUTEX_INITIALIZER { _PTHREAD_MUTEX_SIG_init, {0} }
#define PTHREAD_COND_INITIALIZER  { _PTHREAD_COND_SIG_init, {0} }
int pthread_mutex_lock(pthread_mutex_t *mutex);
int pthread_mutex_unlock(pthread_mutex_t *mutex);
int pthread_cond_broadcast(pthread_cond_t *cond);
int pthread_cond_timedwait(pthread_cond_t *cond, pthread_mutex_t *mutex, const struct timespec *abstime);
int pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*start_routine)(void *), void *arg);
int pthread_detach(pthread_t thread);
