/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <stdbool.h>
typedef struct objc_object *id;
typedef struct objc_class *Class;
typedef struct objc_selector *SEL;
typedef struct objc_method *Method;
typedef void (*IMP)(void);
#define Nil ((Class)0)
Class objc_getClass(const char *name);
SEL sel_registerName(const char *str);
Method class_getInstanceMethod(Class cls, SEL name);
IMP method_getImplementation(Method m);
const char *method_getTypeEncoding(Method m);
bool class_addMethod(Class cls, SEL name, IMP imp, const char *types);
IMP method_setImplementation(Method m, IMP imp);
