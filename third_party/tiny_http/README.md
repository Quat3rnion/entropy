# Patched copy of tiny_http 0.12.0

This directory contains the source of [tiny_http 0.12.0](https://github.com/tiny-http/tiny-http)
from crates.io, with the changes below. The licence is MIT or Apache-2.0, as in the
original crate.

## The changes

A client that has no account must not be able to stop the process, or to make
it use memory without a limit. A proxy and this server must agree on the end of
each request.

- `src/util/equal_reader.rs` discards an unread body with a fixed buffer, and
  stops after 64 MiB. The original allocates the full declared size.
- `src/util/chunked_reader.rs` replaces the external chunk decoder. The lines
  around the data have a fixed limit.
- `src/client.rs` limits a request head to 64 KiB and 128 headers, and answers
  431 above that.
- `src/client.rs` closes the connection when the end of a body was not found,
  so that the rest is not used as a new request.
- `src/request.rs` answers 400 when the body length is not clear: a
  `Content-Length` that is not a number or has two values, a
  `Content-Length` together with `Transfer-Encoding`, or an encoding other than
  `chunked`. `src/client.rs` also refuses folded headers.
- `src/client.rs` answers an unsupported HTTP version without a deadlock.
- `src/lib.rs` closes a connection that sends nothing for 180 seconds, and
  continues after an error of `accept`. A head must be complete 60 seconds
  after its first byte, and the discard of a body ends after 30 seconds.
- `src/util/task_pool.rs` drops a connection when no thread is available.

The original tests, benchmarks, examples and TLS dependencies are not included.
The tests are
`crates/server/tests/declared_body.rs` and the unit tests of this copy.

Remove this copy when a tiny_http release contains an equivalent change.
