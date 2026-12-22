# compile(), eval(), exec(), globals() and locals()

`eval(source, /, globals=None, locals=None)` and `exec(source, /, globals=None, locals=None, *, closure=None)` compile
`source` when called and run it in the namespace CPython would: the module globals for a call at module scope, a
snapshot of the function's locals (PEP 667) plus the module globals inside a function, or the dicts passed as
arguments.
Functions defined by a snippet under a `globals` dict resolve their globals through that dict at every call:
`ns = {'x': 1}; exec('def f(): return x', ns); ns['x'] = 2; ns['f']()` returns `2`.
The snippet can call host functions and raise into the caller.
A top-level `await`, including in class bodies, is rejected unless the code was compiled with
`ast.PyCF_ALLOW_TOP_LEVEL_AWAIT` (see [top-level await](#top-level-await)).

`compile(source, filename, mode, flags=0, dont_inherit=False, optimize=-1)` parses `source` and gives a code object
that `eval()` and `exec()` take in place of a string.
The code object carries its own mode, so `eval()` of an `'exec'` one runs a module body and gives `None`, and
`exec()` of an `'eval'` one evaluates the expression and throws the value away, as in CPython.

## Code objects

Monty compiles a snippet against the namespace it runs in, and that namespace is not known until `eval()` or `exec()`,
so a code object carries the source rather than bytecode and the compilation happens where it runs.
A syntax error still reaches the caller of `compile()`.

- **A code object has no attributes.**
    `co_name`, `co_filename`, `co_code`, `co_consts`, `co_flags` and the rest raise `AttributeError`, and there is no
    `types.CodeType` to build one with or to check against.
- **A syntax error that `compile()` raises reads `File "<string>"`.**
    Frames of the code read the `filename` in a traceback and print none of its lines, as in CPython, but the parse
    in `compile()` itself does not name it.
- **The source is parsed again at every run**, so compiling once and running many times saves no work.
- **`repr()` is `<code object <module>, file "f.py">`**, where CPython writes the qualified name, the address and the
    first line number.
- **Two code objects are equal when they run the same source in the same mode.**
    CPython compares the compiled code, so `compile('1+1', 'f', 'eval') == compile('1 + 1', 'f', 'eval')` is `True` in
    CPython and `False` in Monty.

## compile() arguments

- `source` must be a `str` or a UTF-8 `bytes` or `bytearray` buffer.
    CPython also takes an AST object; Monty's `ast` module has no node classes.
- `filename` must be a `str` or UTF-8 `bytes`.
    CPython also takes an `os.PathLike`.
- `mode` must be `'exec'` or `'eval'`.
    `'single'` raises `NotImplementedError: compile() does not yet support the 'single' mode`, because it would have to
    echo the value of an expression statement and Monty has no `sys.displayhook`.
    Any other string raises CPython's `ValueError: compile() mode must be 'exec', 'eval' or 'single'`.
- `flags` must be `0` or `ast.PyCF_ALLOW_TOP_LEVEL_AWAIT` alone.
    Every other flag CPython takes selects a `__future__` feature or an AST form Monty does not have, so any other
    value, including the top-level-await flag combined with another flag, raises
    `ValueError: compile(): unrecognised flags`.
- `dont_inherit` is accepted and ignored: it only governs which `__future__` features the caller passes down.
- `optimize` must be `-1`.
    `0`, `1` and `2` raise `NotImplementedError: compile() does not yet support the optimize argument`; any other
    value raises CPython's `ValueError: compile(): invalid optimize value`.
- The `module` argument of CPython 3.15 is not accepted.

## Top-level await

A code object compiled with `flags=ast.PyCF_ALLOW_TOP_LEVEL_AWAIT` may await at its top level.
As in CPython, `eval()` of one whose body awaits gives a coroutine that runs the body in the namespace `eval()` was
given, and `exec()` throws that coroutine away and gives `None`.
A body that awaits nothing runs at once, as without the flag.

- **`compile()` does not check where an `await` stands.**
    Without the flag, an `await` outside a function raises `SyntaxError: 'await' outside function` when `eval()` or
    `exec()` runs the code object, where CPython raises it from `compile()`.
- **A coroutine that is never awaited says nothing**, where CPython warns
    `RuntimeWarning: coroutine '<module>' was never awaited`.

## eval() and exec() arguments

- `source` must be a `str`, a UTF-8 `bytes` or `bytearray` buffer, or a code object from `compile()`.
    `closure` must be `None` (the default); non-`None` values raise `TypeError`.
- `globals` defaults to `None`, using the caller's globals; non-`None` values must be a `dict`.
    CPython 3.15 also accepts a `frozendict` with a `__builtins__` entry; Monty does not implement `frozendict`.
- `locals` defaults to `None`, using `globals` when an explicit globals dict is passed, or the caller's locals otherwise.
    Non-`None` values must be a `dict`; CPython accepts any mapping.
    In a class body, implicit locals must also be a `dict`. If `__prepare__` returns a different mapping,
    `eval(source)` and `exec(source)` raise `NotImplementedError`.

## Namespace divergences

- **A builtin rebound at module scope only by a snippet is not seen by the rest of that module scope.**
    After `exec('len = 5')` or `exec('from math import *')`, `len` and `pow` read at module level in the same feed
    are still the builtins; functions and later REPL feeds see the new bindings.
    Module-level reads of a builtin name the module never assigns are resolved to the builtin at compile time.
- **`__builtins__` is never inserted into a `globals` dict.** `exec('x = 1', ns)` leaves `ns == {'x': 1}`, where
    CPython adds a `'__builtins__'` entry; reading it in Monty raises `NameError` unless it was explicitly supplied or assigned.
- **Module dunders under a `globals` dict raise `NameError`** unless the dict defines them.
    CPython resolves them through the `builtins` module, so `exec('print(__name__)', {})` prints `builtins`.
    Without a `globals` dict the snippet uses Monty's read-only [module-level dunders](language.md#module-level-dunder-variables),
    so assigning to them, including through a `global` declaration, raises `NotImplementedError`.
    The assignment is rejected before any snippet statement runs; its traceback points to the assignment's line.
    This restriction does not apply to explicit globals dictionaries.
- **A host-served name first read inside a snippet is cached as a module global**, as for any other read of an undefined
    global; see [name lookups](../host-functions.md).
    A snippet run under a `globals` dict never asks the host: only the dict and the builtins are consulted, which is what
    CPython does with `exec(source, {})`.

## Errors

- A `SyntaxError` in the snippet carries CPython's `(<string>, line N)` suffix, but the message before it is the
    parser's own wording, and the traceback has no extra `File "<string>", line N` frame for the syntax error.
- An unexpected indent, such as `eval('\n  1')`, `eval('1\n  ')` or `exec('  x = 1')`, raises `SyntaxError` rather
    than `IndentationError`, which Monty does not implement (see [exceptions.md](exceptions.md)).
- A source with no expression in it reports its `SyntaxError` one line later than CPython when it is empty, holds only
    spaces and tabs, or ends with a newline: `eval('')` and `eval('  ')` report `line 1` (CPython: `line 0`), and
    `eval('\n')` and `eval('#c\n')` report `line 2` (CPython: `line 1`).
- A lone `\r` does not start a new line in snippet line numbers: `eval('(1,\r1/0)')` reports `line 1`, where CPython
    reports `line 2`.
- Frames of snippet code appear in tracebacks as `File "<string>", line N, in <module>` with no source line, as in
    CPython.

## globals()

- Outside an `exec()` / `eval()` globals dict, `globals()` returns a fresh `dict` of the bound module globals, not the
    module namespace itself: writes to it are not reflected, a name bound after the call is absent,
    `globals() is globals()` is `False`, and the module-level dunders are absent.
    Module globals are slots rather than a dict, so there is no namespace object to hand back.
- At module scope `globals() is locals()` is `False`, where CPython returns the one module namespace for both.
- Inside a snippet, and in a function a snippet defines, `globals()` is the snippet's `globals` dict itself, as in
    CPython: writes through it are seen by everything that shares it.

## locals()

- At module scope `locals()` returns the same snapshot `globals()` does, not the module namespace itself:
    writes to it are not reflected, `locals() is locals()` is `False`, and the module-level dunders are absent.
- Inside a function it is a snapshot of the named locals, with captured variables read through their cells, as in
    CPython 3.13 and later.
    A function with both `*args` and keyword-only parameters lists `*args` before the keyword-only parameters; CPython
    lists the keyword-only parameters first.
- Inside a snippet it is the snippet's `locals` dict, or its `globals` dict when the two are the same, as in CPython.

## Type checking

Snippet source is never type-checked.
A session with type checking enabled checks the code it is fed; `eval()` and `exec()` compile their strings at
runtime, where no checker runs, so a call a host function stub would reject is only caught by the host function itself.

## Resource use

Parsing and compilation count against `max_feed_duration` and `max_turn_duration`.
Once a snippet starts executing, its source, literals, functions and bytecode remain allocated for the rest of the
session, counted against `max_memory`, even if execution raises an exception.
A snippet rejected before execution, including one refused by the recursion limit, retains none of its compilation
products.
See [execution-time accounting](../resource-limits.md#time).
