/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
extern void *_Block_copy(const void *aBlock);
extern void _Block_release(const void *aBlock);
#define Block_copy(...) ((__typeof(__VA_ARGS__))_Block_copy((const void *)(__VA_ARGS__)))
#define Block_release(...) _Block_release((const void *)(__VA_ARGS__))
