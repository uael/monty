# Comprehensions and generator expressions

For generator-specific restrictions, see [generators.md](generators.md).

## Divergences from CPython

- **Unpacking in a comprehension's result expression is unsupported.** Forms such as `[*xs for xs in groups]` and `{**d for d in mappings}` raise `NotImplementedError` before execution.
    Unpacking in the `for` target is unaffected.
- **A store in a target reads the earlier clause's binding of a later name.**
    In `[... for x in xs for d[x], x in pairs]`, the store `d[x]` reads the `x` of the first clause on each
    iteration, where CPython reads the `x` that the previous iteration of the second clause bound.
- **`locals()` omits active loop targets** in both comprehensions and generator expressions.
    CPython includes them in the body.
- **Maximum number of `for` clauses.** Monty caps a single comprehension at
    255 `for` clauses; exceeding this raises
    `SyntaxError: comprehension has too many nested clauses (N); maximum is 255`.
    List, set and dict comprehensions can hit a tighter
    `SyntaxError: comprehension target + iterator count exceeds u8 depth operand` before that point.
    CPython has no equivalent compile-time limit.
