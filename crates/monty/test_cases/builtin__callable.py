"""Tests for the callable() builtin function."""

import collections
import functools
import math

# --- Builtin functions and types ---
assert callable(len) is True
assert callable(print) is True
assert callable(abs) is True
assert callable(callable) is True
assert callable(int) is True
assert callable(float) is True
assert callable(str) is True
assert callable(list) is True
assert callable(dict) is True
assert callable(tuple) is True
assert callable(object) is True


# --- User functions, lambdas, closures ---
def f():
    pass


assert callable(f) is True

g = lambda x: x + 1
assert callable(g) is True


def outer():
    x = 10

    def inner():
        return x

    return inner


assert callable(outer()) is True


# --- Classes and instances ---
class Plain:
    pass


assert callable(Plain) is True
p = Plain()
assert callable(p) is False


class HasCall:
    def __call__(self):
        return 42


assert callable(HasCall) is True
h = HasCall()
assert callable(h) is True
assert h() == 42


class BaseCall:
    def __call__(self):
        return 1


class SubCall(BaseCall):
    pass


assert callable(SubCall()) is True


class CallNone:
    __call__ = None


assert callable(CallNone()) is True

# Instance attribute __call__ does NOT make it callable per CPython protocol
p.call_attr = lambda: 1
p.__call__ = lambda: 1
assert callable(p) is False

# Bound methods
assert callable(h.__call__) is True

# Module functions and partials
assert callable(math.sin) is True
part = functools.partial(len)
assert callable(part) is True
assert callable(list[int]) is True

# NamedTuple class vs instance
Point = collections.namedtuple('Point', ['x', 'y'])
assert callable(Point) is True
p_nt = Point(1, 2)
assert callable(p_nt) is False
part_point = functools.partial(Point, 10)
assert callable(part_point) is True
assert part_point(20) == Point(10, 20)

# --- Non-callable primitives ---
assert callable(0) is False
assert callable(42) is False
assert callable(-100) is False
assert callable(3.14) is False
assert callable(True) is False
assert callable(False) is False
assert callable(None) is False
assert callable('string') is False
assert callable(b'bytes') is False
assert callable([1, 2, 3]) is False
assert callable((1, 2)) is False
assert callable({'a': 1}) is False
assert callable({1, 2}) is False

# --- Error paths: argument counts and kwargs ---
try:
    callable()
except TypeError as e:
    assert str(e) == 'callable() takes exactly one argument (0 given)'
else:
    raise AssertionError('expected TypeError')

try:
    callable(1, 2)
except TypeError as e:
    assert str(e) == 'callable() takes exactly one argument (2 given)'
else:
    raise AssertionError('expected TypeError')

try:
    callable(1, 2, 3)
except TypeError as e:
    assert str(e) == 'callable() takes exactly one argument (3 given)'
else:
    raise AssertionError('expected TypeError')

try:
    callable(obj=len)
except TypeError as e:
    assert str(e) == 'callable() takes no keyword arguments'
else:
    raise AssertionError('expected TypeError')

try:
    callable(len, x=1)
except TypeError as e:
    assert str(e) == 'callable() takes no keyword arguments'
else:
    raise AssertionError('expected TypeError')

# === Functions, lambdas and methods ===
import math
import re
from collections import namedtuple
from functools import partial


def plain(a=1):
    return a


def capturing():
    held = 1
    return lambda: held


assert callable(plain) == True
assert callable(capturing) == True
assert callable(capturing()) == True
assert callable(lambda: 1) == True


# === Classes and their instances ===
class Holder:
    def method(self):
        return 1


holder = Holder()
assert callable(Holder) == True
assert callable(Holder.method) == True
assert callable(holder.method) == True
assert callable(holder) == False

# === Builtins, types and exception classes ===
assert callable(len) == True
assert callable(print) == True
assert callable(int) == True
assert callable(list) == True
assert callable(type) == True
assert callable(ValueError) == True
assert callable(ValueError('boom')) == False

# === Values that are not callable ===
assert callable(None) == False
assert callable(1) == False
assert callable(1.5) == False
assert callable('len') == False
assert callable(b'len') == False
assert callable([len]) == False
assert callable({'len': len}) == False
assert callable((len,)) == False
assert callable(range(3)) == False
assert callable(math) == False
assert callable(...) == False
assert callable(NotImplemented) == False


# === Iterators and generators: the factory is callable, the object is not ===
def counter():
    yield 1


assert callable(counter) == True
assert callable(counter()) == False
assert callable(iter([1])) == False
assert callable(i for i in [1]) == False

# === Library objects ===
Point = namedtuple('Point', 'x y')
assert callable(Point) == True
assert callable(Point(1, 2)) == False
assert callable(partial(Point, 1)) == True
assert callable(re.compile('a')) == False
assert callable(re.compile('a').match('a')) == False
assert callable(list[int]) == True
