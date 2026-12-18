/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <sys/socket.h>
struct sockaddr_un {
    uint8_t sun_len;
    sa_family_t sun_family;
    char sun_path[104];
};
_Static_assert(sizeof(struct sockaddr_un) == 106, "Darwin arm64 sockaddr_un");
