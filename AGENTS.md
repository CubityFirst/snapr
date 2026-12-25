# Working on snapr

[CONTRIBUTING.md](CONTRIBUTING.md) has the commands and the commit format.
Builds here often share the machine with others, so:

- To try a change in the app, build with `--profile local`, not `--release`.
- Use plain `cargo`, not `cargo +version`, and the default `target/`: another
  toolchain or target folder compiles every dependency again.
- While iterating, run the tests for what you're changing (`cargo test
  overlay::`), then all of them and clippy once before pushing.
- Keep a command's full output in a file if you'll want it again
  (`cargo test > test.log 2>&1`), rather than running it again with another
  filter.
