# Working on snapr

[CONTRIBUTING.md](CONTRIBUTING.md) has the commands and the commit format.
Builds here often share the machine with others, so:

- Run at most three agents at once, subagents included, and give each more to
  do rather than starting more. With seven or more commands running together,
  simple ones like `git log` and `grep` took 14-19 seconds, not 3.
- To try a change in the app, build with `--profile local`, not `--release`.
- Use plain `cargo`, not `cargo +version`: another toolchain compiles every
  dependency again.
- Leave `target/` where it is. Don't point `CARGO_TARGET_DIR` at another
  checkout's: Cargo can take that checkout's build for yours, and tests then
  pass without your code having been compiled.
- While iterating, run the tests for what you're changing (`cargo test
  overlay::`), then all of them and clippy once before pushing.
- Keep a command's full output in a file if you'll want it again
  (`cargo test > test.log 2>&1`), rather than running it again with another
  filter.
