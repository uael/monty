//! The option of a session that writes no address in a repr, so a program that runs again on
//! another heap, as a host replays it from a record, shows the same text.
use monty::MontyRepl;
use monty_types::{CompileOptions, PrintWriter, ResourceLimits, ResourceTracker};

const CODE: &str =
    "class A:\n    pass\nasync def gates():\n    pass\ndef f():\n    pass\nc = gates()\n[repr(A()), repr(c), repr(f)]";

fn repl() -> MontyRepl {
    MontyRepl::new(
        "addresses.py",
        ResourceTracker::new(ResourceLimits::default()),
        CompileOptions::default(),
    )
}

fn shown(mut repl: MontyRepl) -> String {
    format!("{:?}", repl.feed_run(CODE, vec![], PrintWriter::Disabled).unwrap())
}

#[test]
fn a_repr_writes_the_address_of_an_object_by_default() {
    let got = shown(repl());
    assert_eq!(got.matches(" at 0x").count(), 3, "{got}");
}

#[test]
fn a_session_without_addresses_writes_none_in_a_repr() {
    let got = shown(repl().without_addresses());
    assert!(!got.contains(" at 0x"), "{got}");
    for one in ["A object>", "<coroutine object gates>", "<function f>"] {
        assert!(got.contains(one), "{one} in {got}");
    }
}
