# Exceptions

Monty implements a fixed set of exception classes, listed below. Sandboxed
code **cannot define new exception classes**: the `class` statement exists
(see [classes.md](classes.md)) but classes cannot inherit, so there is no way
to subclass `BaseException`/`Exception`. `raise` must therefore use one of
these built-ins; `raise MyClass()` on a plain user class raises
`TypeError: exceptions must derive from BaseException`, as in CPython.

## Implemented exception classes

`BaseException`, `Exception`, `SystemExit`, `KeyboardInterrupt`,
`ArithmeticError`, `OverflowError`, `ZeroDivisionError`, `LookupError`,
`IndexError`, `KeyError`, `RuntimeError`, `NotImplementedError`,
`RecursionError`, `AttributeError`, `NameError`,
`UnboundLocalError`, `ValueError`, `UnicodeDecodeError`, `UnicodeEncodeError`,
`ImportError`, `ModuleNotFoundError`, `OSError`, `FileNotFoundError`, `FileExistsError`,
`IsADirectoryError`, `NotADirectoryError`, `PermissionError`,
`AssertionError`, `MemoryError`, `StopIteration`, `GeneratorExit`,
`SyntaxError`, `TimeoutError`, `TypeError`.

Module-specific: `dataclasses.FrozenInstanceError` (a subclass of `AttributeError`, which code imports from
`dataclasses`, as in CPython), `json.JSONDecodeError` and `tomllib.TOMLDecodeError` (subclasses of `ValueError`),
`re.PatternError` / `re.error`, `io.UnsupportedOperation` (catchable as
both `OSError` and `ValueError`, matching CPython's dual parentage),
`asyncio.CancelledError` (a direct `BaseException` subclass, which nothing
in Monty raises — see [asyncio.md](asyncio.md)).

## Exception classes NOT implemented

`Warning` and all its subclasses (`DeprecationWarning`, etc.),
`BufferError`, `EOFError`, `FloatingPointError`,
`ConnectionError` and subclasses (`ConnectionAbortedError`,
`ConnectionRefusedError`, `ConnectionResetError`,
`BrokenPipeError`), `BlockingIOError`, `ChildProcessError`,
`InterruptedError`, `ProcessLookupError`, `ReferenceError`,
`StopAsyncIteration`, `SystemError`, `TabError`, `IndentationError`,
`UnicodeError` (parent), `UnicodeTranslateError`,
`EncodingWarning`, `EnvironmentError` / `IOError` aliases,
`ExceptionGroup` / `BaseExceptionGroup` (see [language.md](language.md)).

## Constructor signature

Every exception constructor takes any positional arguments and keeps them in
`args`. No class reads them further: `OSError(2, 'no')` stays an `OSError`
whose `str()` is `(2, 'no')` with no `errno`, and
`UnicodeDecodeError(encoding, obj, start, end, reason)` has no fields and checks
none. Keywords raise `TypeError`, where CPython takes a few, such as
`ImportError(name=...)`.

The message for the traceback and the host is made when the exception is
constructed, so the `__str__` of a lone argument runs then, which CPython never
does, and a nest of exceptions past the recursion limit raises `RecursionError`
there. A host sees that message in place of the arguments. An exception that
stands inside its own arguments shows there as `...`, one level before CPython.

## Attributes

- `exc.args` — a tuple of what the constructor was given. An exception that
    Monty itself raises holds its message alone.

- `str(exc)` — as `BaseException.__str__` makes it of `args`.

- `KeyError` always carries the missing key's `str()` text rather than the key
    itself, so `str(exc)` and `repr(exc)` quote non-string keys:
    `{}[1]` gives `KeyError('1')` where CPython gives `KeyError(1)`, and a
    `bytes` key gives `KeyError("b'a'")`.
    The key's `__str__` therefore runs when the `KeyError` is raised, which CPython never does.
    An exception from it is replaced by the type name (`KeyError('<K>')`), but a resource limit hit inside it
    ends the run with `MemoryError` or `TimeoutError` where CPython raises a plain `KeyError`.

- `repr(exc)` — `ClassName('message')` matching CPython, **except**
    `UnicodeDecodeError`/`UnicodeEncodeError`: CPython reprs these from their
    real 5-field constructor (`UnicodeDecodeError('ascii', b'\xff', 0, 1, 'ordinal not in range(128)')`), which Monty
    doesn't track, so Monty's
    `repr()` uses the generic single-message form instead.

- The dotted exception classes — `json.JSONDecodeError`, `tomllib.TOMLDecodeError`, `re.PatternError`,
    `binascii.Error`, `binascii.Incomplete`, `_csv.Error`, `asyncio.CancelledError` — repr under their qualified name:
    `binascii.Error('bad')` where CPython gives `Error('bad')`.
    `type(exc).__name__` and `str(type(exc))` match CPython.

- `exc.__cause__`, `exc.__context__` and `exc.__suppress_context__` are read-only: `exc.__cause__ = other` raises
    `AttributeError`, where CPython accepts an exception or `None`.

- An exception rebuilt from a copy loses its chain, and holds its message in place of arguments that are not one
    string: one that escapes a nested synchronous call (a `sorted()` key,
    `json.dumps(default=...)`, a `__repr__`) reaches the outer handler with `__cause__` reset to `None`,
    `__suppress_context__` to `False`, and `__context__` set to the exception the *caller* was handling, if any,
    rather than the one the callee was handling.

- A chain that forms a cycle (`raise e from e`) is only reclaimed when the session ends, since exceptions are not
    cycle-collected.

**Not implemented:** `__traceback__`, `__notes__`, `add_note()`. A traceback printed for an exception with a
`__cause__` or `__context__` shows that exception alone: CPython's chained output (`The above exception was the direct cause of the following exception:`) is not produced, inside the sandbox or at the host boundary.

## Custom subclasses

`class Refused(Exception):` works, and so does a subclass of that. An instance
is raisable and catchable, `args` follows `BaseException`, and the traceback
names the sandbox class. Raising an instance of a class that does *not* descend
from a builtin exception still fails with
`TypeError: exceptions must derive from BaseException`.

Divergences:

- **The type a host sees is the builtin ancestor.** A `MontyException` carries
    the class name alongside `exc_type`, which stays the nearest builtin the
    class descends from (`Exception` for `class Refused(Exception)`). A host
    that matches on the type keeps matching; one that wants the sandbox name
    reads it from the exception.
- **A custom `__str__` does not change the traceback.** The message a raise
    records is rendered from `args`, as `BaseException.__str__` does, because a
    raise cannot run sandbox code while it is unwinding. `str(exc)` inside the
    sandbox still dispatches `__str__`.
- **`__cause__`, `__context__` and `__suppress_context__` are attributes of the
    instance.** `raise X from Y` and a raise in a handler record them as on a
    builtin exception, and an assignment to one of them is an ordinary
    attribute write, where a builtin exception refuses it.
- **`__traceback__` is absent**, so an exception cannot be re-raised with a
    traceback it carries.
- **`BaseException.__init__` is not callable.** A class that writes its own
    `__init__` and wants `args` assigns `self.args` itself; there is no
    `super().__init__(...)` to call, since `super()` does not exist (see
    [classes.md](classes.md)).

## Control flow in `finally`

`break`/`continue`/`return` inside a `finally` block follows CPython
semantics (the finally body runs exactly once and a `return`/`break`/
`continue` that exits it discards any in-flight exception), but Monty does
not emit CPython 3.14's PEP 765 `SyntaxWarning` for such statements, having
no warnings machinery.

## Attribute errors on type objects

`list.nonexistent` raises `AttributeError: type object 'list' has no attribute 'nonexistent'`, naming the class rather
than the metaclass, and calling it
(`list.nonexistent()`) reports the same message. Both use Monty's name for the
class, which differs from CPython's for one builtin: `pathlib.Path` reports
`PosixPath`, because Monty has a single type where CPython has the `Path`
class and its `PosixPath` instances (see [pathlib.md](pathlib.md)).

## Traceback behaviour

Tracebacks are formatted to match CPython, including the
`File "...", line N, in <function>` lines and `~` caret markers (Monty
uses `~` where CPython uses `^`; the test harness normalizes between
them). Frame names use `<module>` for top-level code.

Known caret divergences:

- CPython suppresses carets on a frame whose location is exactly the call in a
    simple `name = f(...)` assignment or `return f(...)` statement (a noise
    heuristic in `traceback._should_show_carets`); Monty always draws carets for
    the frame's range.
- For a frame whose location spans multiple lines (e.g. a caller frame covering
    a whole multi-line `class` statement), Monty renders the CPython-style source
    block (all lines when the range covers at most three, otherwise
    `...<N lines>...` elision) but never draws caret markers under it, where
    CPython draws multi-line carets for partial-line ranges such as a multi-line
    binary expression.

Monty never emits CPython's `Did you mean: '...'?` suggestions on
`NameError`/`AttributeError`. This divergence is invisible to the test
suite: `scripts/run_traceback.py` strips the suggestions from CPython's output
before comparison, so traceback tests cannot catch it.

An exception raised inside a Python callable that native code invokes
*synchronously* — a user-defined
`__iter__`/`__next__`/`__contains__`/`__repr__`/`__str__`, and the body of a
generator that something walks for you (`for`, `next()`, `list()`, a
comprehension; see [generators.md](generators.md)) — omits the **calling**
frame from its traceback; the callee frame is present.
CPython shows both. The re-entrant call path (`evaluate_function`) does not
splice the host call site into the traceback. The exception type and message
are unaffected.
