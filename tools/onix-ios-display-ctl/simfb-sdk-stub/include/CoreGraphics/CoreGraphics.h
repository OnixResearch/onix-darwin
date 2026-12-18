/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
typedef double CGFloat;
typedef struct CGPoint { CGFloat x; CGFloat y; } CGPoint;
typedef struct CGSize { CGFloat width; CGFloat height; } CGSize;
typedef struct CGRect { CGPoint origin; CGSize size; } CGRect;
_Static_assert(sizeof(CGSize) == 16, "Darwin arm64 CGSize");
_Static_assert(sizeof(CGRect) == 32, "Darwin arm64 CGRect");
extern const CGSize CGSizeZero;
static inline CGSize CGSizeMake(CGFloat width, CGFloat height) {
    CGSize s = { width, height };
    return s;
}
