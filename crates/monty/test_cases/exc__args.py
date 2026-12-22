# === Exception .args attribute ===
try:
    raise ValueError('test message')
except ValueError as e:
    assert e.args == ('test message',)
    assert e.args[0] == 'test message'

try:
    raise ValueError()
except ValueError as e:
    assert e.args == ()

try:
    raise TypeError('type error')
except TypeError as e:
    assert e.args[0] == 'type error'

# === args that are not one string ===
for exc, args, text, shown in [
    (ValueError(1), (1,), '1', 'ValueError(1)'),
    (ValueError('a', 2), ('a', 2), "('a', 2)", "ValueError('a', 2)"),
    (ValueError([1, 2]), ([1, 2],), '[1, 2]', 'ValueError([1, 2])'),
    (ValueError(None), (None,), 'None', 'ValueError(None)'),
    (ValueError(()), ((),), '()', 'ValueError(())'),
    (KeyError(3), (3,), '3', 'KeyError(3)'),
    (KeyError(('a', 1)), (('a', 1),), "('a', 1)", "KeyError(('a', 1))"),
    (KeyError('a', 'b'), ('a', 'b'), "('a', 'b')", "KeyError('a', 'b')"),
    (RuntimeError(ValueError(4)), None, '4', 'RuntimeError(ValueError(4))'),
    (SystemExit(1), (1,), '1', 'SystemExit(1)'),
]:
    try:
        raise exc
    except BaseException as caught:
        assert caught is exc, 'the raised object is the one caught'
        assert args is None or caught.args == args, f'args of {shown}'
        assert str(caught) == text, f'str of {shown}'
        assert repr(caught) == shown, f'repr of {shown}'

# the arguments are the objects given, so a later change of one shows
seen = []
held = ValueError(seen)
seen.append('late')
assert held.args[0] is seen
assert str(held) == "['late']" and repr(held) == "ValueError(['late'])"

# an exception inside its own argument
seen.append(held)
assert repr(held).startswith("ValueError(['late', ")
seen.clear()

# a deep nest of arguments ends at the limit of recursion, or is shown whole, with no crash
deep = ValueError(0)
try:
    for _ in range(5000):
        deep = ValueError(deep)
    assert str(deep) == '0'
    repr(deep)
except RecursionError:
    pass


# through a function, a generator and a cause
def fails(n):
    raise LookupError(n, n + 1)


def yields():
    try:
        yield 1
    except LookupError as caught:
        yield caught.args
    raise ValueError(5)


steps = yields()
next(steps)
try:
    fails(1)
except LookupError as caught:
    assert steps.throw(caught) == (1, 2)
try:
    next(steps)
except ValueError as caught:
    assert caught.args == (5,)
try:
    try:
        fails(3)
    except LookupError as first:
        raise ValueError(first) from first
except ValueError as caught:
    assert caught.args[0] is caught.__cause__ and caught.__cause__.args == (3, 4)

# keywords are refused with a TypeError that code can catch
try:
    ValueError(a=1)
except TypeError as caught:
    assert str(caught) == 'ValueError() takes no keyword arguments'
else:
    raise AssertionError('should raise an error')
