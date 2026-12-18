/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
typedef enum memory_order {
    memory_order_relaxed = __ATOMIC_RELAXED,
    memory_order_consume = __ATOMIC_CONSUME,
    memory_order_acquire = __ATOMIC_ACQUIRE,
    memory_order_release = __ATOMIC_RELEASE,
    memory_order_acq_rel = __ATOMIC_ACQ_REL,
    memory_order_seq_cst = __ATOMIC_SEQ_CST
} memory_order;
#define atomic_load(p) __c11_atomic_load((p), __ATOMIC_SEQ_CST)
#define atomic_store(p, v) __c11_atomic_store((p), (v), __ATOMIC_SEQ_CST)
#define atomic_load_explicit(p, m) __c11_atomic_load((p), (m))
#define atomic_store_explicit(p, v, m) __c11_atomic_store((p), (v), (m))
#define atomic_thread_fence(m) __c11_atomic_thread_fence((m))
