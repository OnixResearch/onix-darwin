/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stddef.h>
typedef uint8_t sa_family_t;
typedef uint32_t socklen_t;
#define AF_UNIX 1
#define SOCK_STREAM 1
struct sockaddr {
    uint8_t sa_len;
    sa_family_t sa_family;
    char sa_data[14];
};
_Static_assert(sizeof(struct sockaddr) == 16, "Darwin arm64 sockaddr");
int socket(int domain, int type, int protocol);
int bind(int sockfd, const struct sockaddr *addr, socklen_t addrlen);
int listen(int sockfd, int backlog);
int accept(int sockfd, struct sockaddr *addr, socklen_t *addrlen);
