//! Generator behaviour that Python test cases cannot express: resource limits,
//! idle snapshots, abandoned frames and host boundaries.

use std::{mem, time::Duration};

use monty::{Dump, MontyRepl, MontyRun, RunProgress, Session, SessionRef, dump};
use monty_types::{
    CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject, NameLookupResult, PrintWriter,
    ResourceLimits, ResourceTracker,
};

/// Runs `code` under `limits`, returning its error.
fn run_err(code: &str, limits: ResourceLimits) -> MontyException {
    MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
        .unwrap()
        .run(vec![], ResourceTracker::new(limits), PrintWriter::Stdout)
        .unwrap_err()
}

/// Round-trips an idle REPL through a dump.
fn reload(repl: &MontyRepl) -> MontyRepl {
    let bytes = dump("test.py", None, &[], SessionRef::Idle(repl)).unwrap();
    let Session::Idle(restored) = Dump::load(&bytes).unwrap().state else {
        panic!("expected an idle session")
    };
    *restored
}

/// Each resumed generator frame counts toward the recursion limit, however it is advanced.
#[test]
fn generator_resumption_enforces_recursion_limits() {
    for expression in [
        "yield next(generate(depth - 1))",
        "yield from generate(depth - 1)",
        "for value in generate(depth - 1):\n            yield value",
        "yield sum(generate(depth - 1))",
    ] {
        let code =
            format!("def generate(depth):\n    if depth:\n        {expression}\n    yield 42\nnext(generate(100))");
        let error = run_err(&code, ResourceLimits::default().max_recursion_depth(10));
        assert_eq!(error.exc_type(), ExcType::RecursionError, "{expression}");
    }
}

/// A yield releases the level its resume reserved, so long-running generators stay within a small limit.
#[test]
fn repeated_resumption_releases_recursion_levels() {
    let code = "
def generate():
    for value in range(1000):
        yield value
def delegate():
    yield from generate()
for value in generate():
    pass
assert sum(delegate()) == 499500
";
    MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
        .unwrap()
        .run(
            vec![],
            ResourceTracker::new(ResourceLimits::default().max_recursion_depth(4)),
            PrintWriter::Stdout,
        )
        .unwrap();
}

/// Instruction-time checks run inside a resumed generator frame and an empty delegation loop.
#[test]
fn time_limits_apply_inside_generator_frames() {
    for code in [
        "def generate():\n    yield 1\n    while True:\n        pass\ng = generate()\nnext(g)\nnext(g)",
        "def generate():\n    while True:\n        yield from ()\nnext(generate())",
    ] {
        let error = run_err(
            code,
            ResourceLimits::default().max_feed_duration(Duration::from_millis(10)),
        );
        assert_eq!(error.exc_type(), ExcType::TimeoutError, "{code}");
    }
}

/// Suspended generators survive an idle dump with their locals, shared objects and handled exceptions.
#[test]
fn suspended_generators_round_trip_through_idle_dumps() {
    let mut repl = MontyRepl::new("test.py", ResourceTracker::default(), CompileOptions::default());
    repl.feed_run(
        r"
shared = []
def generate(value):
    yield value
    value.append(42)
    yield value
a = generate(shared)
b = generate(shared)
unstarted = generate(shared)
assert next(a) is shared
assert next(b) is shared
def reraise():
    try:
        raise ValueError('original')
    except ValueError:
        yield 1
        raise
r = reraise()
assert next(r) == 1
def inner():
    yield shared
    return shared
def outer(g):
    assert (yield from g) is shared
    yield 'outer'
delegate = inner()
o = outer(delegate)
assert next(o) is shared
namespace = {'token': []}
exec('def scoped():\n    yield token\n    yield token', namespace)
s = namespace['scoped']()
assert next(s) is namespace['token']
expr = (x * 2 for x in range(5))
assert next(expr) == 0
",
        vec![],
        PrintWriter::Stdout,
    )
    .unwrap();
    let mut restored = reload(&repl);
    restored
        .feed_run(
            r"
assert next(a) is shared
assert next(b) is shared
assert shared == [42, 42]
assert next(a, None) is None
assert next(unstarted) is shared
try:
    next(r)
    assert False, 'expected ValueError'
except ValueError as exc:
    assert str(exc) == 'original'
assert next(o) == 'outer'
assert next(delegate, None) is None
assert next(s) is namespace['token']
assert next(s, None) is None
assert list(expr) == [2, 4, 6, 8]
",
            vec![],
            PrintWriter::Stdout,
        )
        .unwrap();
}

/// A feed abandoned while a generator frame is suspended on a host call completes the generator.
#[test]
fn abandoned_running_generators_complete() {
    let repl = MontyRepl::new("test.py", ResourceTracker::default(), CompileOptions::default());
    let progress = repl
        .feed_start(
            "def generate():\n    yield host_call()\ng = generate()\nnext(g)",
            vec![],
            PrintWriter::Stdout,
        )
        .unwrap();
    let mut repl = progress.into_repl();
    repl.feed_run("assert next(g, 'done') == 'done'", vec![], PrintWriter::Stdout)
        .unwrap();
    let mut restored = reload(&repl);
    restored
        .feed_run("assert next(g, 'done') == 'done'", vec![], PrintWriter::Stdout)
        .unwrap();
}

/// A host function raising `StopIteration('done')` inside a delegate's `__next__`
/// ends the delegation with the message as its value.
#[test]
fn host_stop_iteration_ends_yield_from() {
    let repl = MontyRepl::new("test.py", ResourceTracker::default(), CompileOptions::default());
    let progress = repl
        .feed_start(
            r"
class Iterator:
    def __iter__(self):
        return self
    def __next__(self):
        return host_call()
def outer():
    assert (yield from Iterator()) == 'done'
    yield 42
assert next(outer()) == 42
",
            vec![],
            PrintWriter::Stdout,
        )
        .unwrap();
    let error = MontyException::new(ExcType::StopIteration, Some("done".to_owned()));
    progress
        .into_function_call()
        .unwrap()
        .resume(ExtFunctionResult::Error(error), PrintWriter::Stdout)
        .unwrap()
        .into_complete()
        .unwrap();
}

/// A host function bound directly as `__next__` cannot be driven by `yield from`;
/// the error is raised inside the generator, which then completes.
#[test]
fn yield_from_rejects_external_next() {
    let code = r"
class Iterator:
    __next__ = host_next
    def __iter__(self):
        return self
def outer():
    yield from Iterator()
g = outer()
try:
    next(g)
    assert False, 'expected NotImplementedError'
except NotImplementedError as exc:
    assert str(exc) == 'yield from: this iterator cannot suspend to the host'
assert next(g, None) is None
";
    MontyRun::new(
        code.to_owned(),
        "test.py",
        vec!["host_next".to_owned()],
        CompileOptions::default(),
    )
    .unwrap()
    .run_no_limits(vec![MontyObject::function("host_next", None)])
    .unwrap();
}

/// A consumer that advances in Rust cannot suspend, so a host call in the generator
/// body raises a catchable `NotImplementedError` there; `for` and `next()` suspend normally.
#[cfg(feature = "test-hooks")]
#[test]
fn synchronous_consumers_cannot_suspend_generators() {
    let code = r#"
def generate():
    try:
        yield host_call()
    except NotImplementedError as exc:
        yield str(exc)
assert list._sync(generate()) == [
    "external function 'host_call' cannot suspend in this synchronous context"
]
"#;
    MontyRun::new(
        code.to_owned(),
        "test.py",
        vec!["host_call".to_owned()],
        CompileOptions::default(),
    )
    .unwrap()
    .run_no_limits(vec![MontyObject::function("host_call", None)])
    .unwrap();
}

/// A string `StopIteration` value is its message once it escapes to the host.
#[test]
fn stop_iteration_message_reaches_host() {
    for code in [
        "raise StopIteration('done')",
        "def g():\n    return 'done'\n    yield\nnext(g())",
    ] {
        let error = MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
            .unwrap()
            .run_no_limits(vec![])
            .unwrap_err();
        assert_eq!(error.exc_type(), ExcType::StopIteration, "{code}");
        assert_eq!(error.message(), Some("done"), "{code}");
    }
}

/// Formatting nested `StopIteration` values is bounded by the recursion limit and releases its levels.
#[test]
fn nested_stop_iteration_formatting_is_bounded() {
    for formatter in ["repr", "str"] {
        let code = format!("e = StopIteration()\nfor _ in range(10000):\n    e = StopIteration(e)\n{formatter}(e)");
        let error = run_err(&code, ResourceLimits::default().max_recursion_depth(24));
        assert_eq!(error.exc_type(), ExcType::RecursionError, "{formatter}");
    }
    let code = r"
e = StopIteration()
for _ in range(100):
    e = StopIteration(e)
for formatter in [repr, str]:
    for _ in range(50):
        try:
            formatter(e)
            assert False, 'expected RecursionError'
        except RecursionError:
            pass
        assert repr(StopIteration(42)) == 'StopIteration(42)'
        assert str(StopIteration(42)) == '42'
";
    MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
        .unwrap()
        .run(
            vec![],
            ResourceTracker::new(ResourceLimits::default().max_recursion_depth(24)),
            PrintWriter::Stdout,
        )
        .unwrap();
}

/// Unreachable generators, including ones in cycles and ones referenced by a
/// `StopIteration` value, release every reference.
#[test]
#[cfg(feature = "ref-count-return")]
fn unreachable_generators_release_references() {
    let code = r"
def make_cycle():
    value = []
    def generate(arg):
        yield arg
        yield value
    g = generate(value)
    value.append(g)
    next(g)
for _ in range(100):
    make_cycle()
def temporary():
    value = [[] for _ in range(10)]
    def generate(arg):
        yield arg
    generate(value)
    g = generate(value)
    next(g)
for _ in range(100):
    temporary()
def exception_cycle():
    value = []
    def generate():
        yield 1
        return value
    g = generate()
    next(g)
    try:
        next(g)
    except StopIteration as exc:
        value.append(exc)
for _ in range(100):
    exception_cycle()
def delegation_cycle():
    values = []
    def inner():
        yield values
    def outer():
        yield from inner()
    g = outer()
    values.append(g)
    next(g)
for _ in range(100):
    delegation_cycle()
";
    let output = MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
        .unwrap()
        .run_ref_counts(vec![])
        .unwrap();
    assert!(output.unreachable.is_empty(), "{:?}", output.unreachable);
    assert!(output.heap_count < 50, "{}", output.heap_count);
}

/// A generator returned to the host keeps its function's name, as a coroutine does.
#[test]
fn exported_generator_repr_names_its_function() {
    let code = "def numbers():\n    yield 1\nnumbers()";
    let result = MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default())
        .unwrap()
        .run_no_limits(vec![])
        .unwrap();
    assert_eq!(result, MontyObject::repr("<generator object numbers>"));
}

fn session() -> MontyRepl {
    MontyRepl::new("test.py", ResourceTracker::default(), CompileOptions::default())
}

fn feed(repl: &mut MontyRepl, code: &str) -> MontyObject {
    repl.feed_run(code, vec![], PrintWriter::Stdout).unwrap()
}

fn feed_err(repl: &mut MontyRepl, code: &str) -> String {
    repl.feed_run(code, vec![], PrintWriter::Stdout)
        .unwrap_err()
        .to_string()
}

fn t(value: bool) -> MontyObject {
    MontyObject::bool(value)
}

/// Starts `code` and resolves every leading name lookup to a host function.
fn start(code: &str) -> RunProgress {
    let run = MontyRun::new(code.to_owned(), "test.py", vec![], CompileOptions::default()).unwrap();
    let mut progress = run
        .start(vec![], ResourceTracker::default(), PrintWriter::Stdout)
        .unwrap();
    while let RunProgress::NameLookup(lookup) = progress {
        let name = lookup.name.clone();
        progress = lookup
            .resume(
                NameLookupResult::Value(MontyObject::function(name, None)),
                PrintWriter::Stdout,
            )
            .unwrap();
    }
    progress
}

/// `yield` is only meaningful where there is a frame to suspend, which is
/// CPython's rule and its wording. A class body is refused earlier still, by
/// the parser's own limit on what a class body may hold.
#[test]
fn yield_outside_a_function_is_refused() {
    let mut repl = session();
    let error = feed_err(&mut repl, "yield 1");
    assert!(error.contains("'yield' outside function"), "{error}");
}

/// Closing or throwing into a generator that is mid-step is the one
/// re-entrancy its frame cannot answer, because the frame is already on the
/// stack. CPython answers the same way.
#[test]
fn a_running_generator_can_be_neither_closed_nor_thrown_into() {
    let mut repl = session();
    feed(
        &mut repl,
        "holder = [None]\ndef f():\n    holder[0].close()\n    yield 1\nholder[0] = f()",
    );
    let error = feed_err(&mut repl, "next(holder[0])");
    assert!(error.contains("generator already executing"), "{error}");

    feed(
        &mut repl,
        "box = [None]\ndef g():\n    box[0].throw(ValueError('x'))\n    yield 1\nbox[0] = g()",
    );
    let thrown = feed_err(&mut repl, "next(box[0])");
    assert!(thrown.contains("generator already executing"), "{thrown}");
}

/// `GeneratorExit` is a `BaseException`, so a broad `except Exception` cannot
/// be used to refuse a close.
#[test]
fn generator_exit_is_not_an_exception() {
    let mut repl = session();
    feed(
        &mut repl,
        "def catches_base():\n    try:\n        raise GeneratorExit()\n    except Exception:\n        return 'exception'\n    except BaseException:\n        return 'base'",
    );
    assert_eq!(feed(&mut repl, "catches_base() == 'base'"), t(true));
}

/// A generator suspended inside a `yield from` keeps the delegation across a
/// dump, so the receiver is still reachable from the waiter that comes back.
#[test]
fn a_delegating_generator_survives_dump_and_load() {
    let mut repl = session();
    feed(
        &mut repl,
        "log = []\ndef inner():\n    try:\n        yield 1\n        yield 2\n    finally:\n        log.append('closed')",
    );
    feed(&mut repl, "def outer():\n    yield from inner()\ng = outer()");
    assert_eq!(feed(&mut repl, "next(g) == 1"), t(true));

    let mut back = reload(&repl);
    // The delegation carried across: the receiver still gives its own values,
    // and the exit still reaches it.
    assert_eq!(feed(&mut back, "next(g) == 2"), t(true));
    feed(&mut back, "g.close()");
    assert_eq!(feed(&mut back, "log == ['closed']"), t(true));
}

/// A generator expression stops at a call to the host the way any other
/// generator does: the frame it suspends in is saved with the rest of them.
#[test]
fn a_generator_expression_survives_a_host_call() {
    let code = "\
g = (fetch(x) for x in [1])
first = g.send(None)
first == 42 and next(g, 'end') == 'end'
";
    let call = start(code).into_function_call().expect("the host is asked");
    assert_eq!(call.function_name, "fetch");
    let done = call
        .resume(ExtFunctionResult::Return(MontyObject::int(42)), PrintWriter::Stdout)
        .unwrap();
    assert_eq!(done.into_complete(), Some(t(true)));
}

/// A delegation that spans a call to the host comes back whole. The frame that
/// waits on the receiver is saved with the rest of them, so what it waits on is
/// still known once the host answers.
#[test]
fn a_delegation_survives_a_host_call() {
    let code = "\
log = []

def inner():
    try:
        yield fetch('a')
    finally:
        log.append('receiver closed')

def outer():
    yield from inner()

g = outer()
first = g.send(None)
g.close()
first == 42 and log == ['receiver closed']
";
    let call = start(code).into_function_call().expect("the host is asked");
    assert_eq!(call.function_name, "fetch");
    let done = call
        .resume(ExtFunctionResult::Return(MontyObject::int(42)), PrintWriter::Stdout)
        .unwrap();
    assert_eq!(done.into_complete(), Some(t(true)));
}

/// Answers each call to the host, `fetch(x)`, with `x * 10`, and each lookup
/// of a name with a host function, until the run ends. With `dumping`, the run
/// goes through a dump and a load at each call. Gives the value of the last
/// line and the argument of each call, in order.
fn answer(mut progress: RunProgress, dumping: bool) -> (MontyObject, Vec<i64>) {
    let mut asked = Vec::new();
    loop {
        if dumping && matches!(progress, RunProgress::FunctionCall(_)) {
            let bytes = dump("test.py", None, &[], SessionRef::Running(&progress)).unwrap();
            let Session::Running(back) = Dump::load(&bytes).unwrap().state else {
                panic!("dumped a run, loaded something else")
            };
            // end the dumped original, which releases its heap; the restored copy carries on
            let original = mem::replace(&mut progress, *back);
            original
                .into_function_call()
                .unwrap()
                .abort(MontyException::new(ExcType::RuntimeError, None), PrintWriter::Disabled)
                .unwrap_err();
        }
        progress = match progress {
            RunProgress::NameLookup(lookup) => {
                let name = lookup.name.clone();
                lookup
                    .resume(
                        NameLookupResult::Value(MontyObject::function(name, None)),
                        PrintWriter::Stdout,
                    )
                    .unwrap()
            }
            RunProgress::FunctionCall(call) => {
                assert_eq!(call.function_name, "fetch");
                let x: i64 = call.args.arg(0).unwrap().try_into().unwrap();
                asked.push(x);
                call.resume(ExtFunctionResult::Return(MontyObject::int(x * 10)), PrintWriter::Stdout)
                    .unwrap()
            }
            done => return (done.into_complete().expect("the run completes"), asked),
        };
    }
}

/// A `for` reads a generator on the VM's own loop, as `send()` does, so a call
/// to the host in its body suspends the run, and the loop goes on when the
/// host answers. A comprehension is a `for` too.
#[test]
fn a_for_reads_a_generator_across_a_host_call() {
    let code = "\
total = 0
for v in (fetch(x) for x in [1, 2, 3]):
    total += v
total == 60 and [v for v in (fetch(x) for x in [4])] == [40]
";
    assert_eq!(answer(start(code), false), (t(true), vec![1, 2, 3, 4]));
}

/// A builtin or an instruction that reads a generator whole has it fill a list
/// on the VM's own loop first, then runs on the list, so a call to the host in
/// the body suspends the run.
#[test]
fn a_whole_read_of_a_generator_crosses_a_host_call() {
    for (code, asked) in [
        ("sum(fetch(x) for x in [1, 2]) == 30", vec![1, 2]),
        ("''.join(str(fetch(x)) for x in [1, 2]) == '1020'", vec![1, 2]),
        ("list(fetch(x) for x in [1, 2]) == [10, 20]", vec![1, 2]),
        ("tuple(fetch(x) for x in [1]) == (10,)", vec![1]),
        ("sorted(fetch(x) for x in [2, 1]) == [10, 20]", vec![2, 1]),
        ("max(fetch(x) for x in [1, 2]) == 20", vec![1, 2]),
        ("set(fetch(x) for x in [1]) == {10}", vec![1]),
        ("dict((x, fetch(x)) for x in [1]) == {1: 10}", vec![1]),
        ("[*(fetch(x) for x in [1, 2])] == [10, 20]", vec![1, 2]),
        ("a, b = (fetch(x) for x in [1, 2])\na + b == 30", vec![1, 2]),
        ("out = [0]\nout.extend(fetch(x) for x in [1])\nout == [0, 10]", vec![1]),
    ] {
        assert_eq!(answer(start(code), false), (t(true), asked), "{code}");
    }
}

/// `any()` and `all()` read a generator one value at a time on the VM's own
/// loop, and stop at the value that decides, as CPython does, so the host is
/// asked no further.
#[test]
fn any_and_all_stop_at_the_value_that_decides() {
    for (code, value, asked) in [
        ("any(fetch(x) > 10 for x in [1, 2, 3])", true, vec![1, 2]),
        ("all(fetch(x) < 20 for x in [1, 2, 3])", false, vec![1, 2]),
        ("any(fetch(x) > 90 for x in [1, 2])", false, vec![1, 2]),
    ] {
        assert_eq!(answer(start(code), false), (t(value), asked), "{code}");
    }
}

/// The `next()` builtin reads a generator as its `__next__()` does, and gives
/// its default once the generator is done.
#[test]
fn next_reads_a_generator_across_a_host_call() {
    let code = "\
g = (fetch(x) for x in [1])
next(g) == 10 and next(g, 'end') == 'end'
";
    assert_eq!(answer(start(code), false), (t(true), vec![1]));
}

/// What a generator raises while a reader steps it on the loop reaches the
/// handlers around the reader, as in CPython, and no handler in the body of
/// the loop.
#[test]
fn a_raise_in_a_read_generator_reaches_the_handler_around_the_reader() {
    let code = "\
def g():
    yield fetch(1)
    raise ValueError('no')

seen = []
try:
    for v in g():
        try:
            seen.append(v)
        except ValueError:
            seen.append('body')
except ValueError:
    seen.append('loop')
try:
    sum(g())
except ValueError:
    seen.append('sum')
seen == [10, 'loop', 'sum']
";
    assert_eq!(answer(start(code), false), (t(true), vec![1, 1]));
}

/// A read that waits on the host is a frame and the values on the stack of
/// its reader, so it survives a dump and goes on where it stood.
#[test]
fn a_read_survives_dump_and_load() {
    let code = "\
total = 0
for v in (fetch(x) for x in [1]):
    total += v
(total, sum(fetch(x) for x in [2]), any(fetch(x) > 0 for x in [3]), next(fetch(x) for x in [4])) == (10, 20, True, 40)
";
    assert_eq!(answer(start(code), true), (t(true), vec![1, 2, 3, 4]));
}
