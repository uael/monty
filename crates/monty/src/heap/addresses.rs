//! What a repr writes for the identity of an object, which a session may hide.

use std::fmt;

use super::{Heap, HeapReader};

/// The identity of an object as a repr writes it: ` at 0x…`, or nothing in a session that hides
/// addresses, whose reprs then show the same text whatever the state of its heap.
pub(crate) struct At<I> {
    sign: &'static str,
    id: Option<I>,
}

impl<I: fmt::LowerHex> fmt::Display for At<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.id {
            Some(id) => write!(f, "{}0x{id:x}", self.sign),
            None => Ok(()),
        }
    }
}

impl HeapReader<'_> {
    /// The session writes no address in a repr from now on.
    pub(crate) fn hide_addresses(&mut self) {
        self.heap.addresses = false;
    }
}

impl Heap {
    /// The identity `id` as a repr writes it after the name of an object: ` at 0x…`.
    pub(crate) fn at<I: fmt::LowerHex>(&self, id: I) -> At<I> {
        self.at_with(" at ", id)
    }

    /// The identity `id` as a repr writes it after `sign`, as ` @ ` in the repr of a hash.
    pub(crate) fn at_with<I: fmt::LowerHex>(&self, sign: &'static str, id: I) -> At<I> {
        At {
            sign,
            id: self.addresses.then_some(id),
        }
    }
}
