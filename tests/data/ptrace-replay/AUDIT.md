# Replaying ptrace waits

The three binaries here produced the x86-64 Linux captures in
`src/statemachine/linux/tests/fixtures/`. Run these commands from the repository
root to exercise the state machine without launching the binaries.

```sh
cargo test --locked --lib tests::replay
cargo test --locked --lib tests::replay -- --ignored
```

The second command runs the remaining ignored exec tests. Each asserts the
intended behaviour, so a failure is expected until that bug is fixed.

## Live comparison

Run on Linux with ptrace available. Each output directory contains a trace dump
and an LCOV report. Compare the program's stdout with the corresponding source
line in the report. The captures were made with rustc 1.100.0.

```sh
cargo build --locked --bin cargo-tarpaulin
for bin in replace chain count; do
    out="$PWD/target/ptrace-audit/$bin"
    mkdir -p "$out"
    target/debug/cargo-tarpaulin --ignore-config \
        --manifest-path tests/data/ptrace-replay/Cargo.toml \
        --command build --bin "$bin" --engine ptrace --follow-exec \
        --skip-clean --count --dump-traces --out Lcov --output-dir "$out"
    cat "$out/lcov.info"
done
```

| Binary | Observed execution | Original LCOV result | Where coverage went missing |
| --- | --- | --- | --- |
| `replace` | The root execs itself and prints on line 6 | 0 hits | Exit skipped the root PID even though the replacement owned a separate trace map. |
| `chain` | The child prints on line 9, execs itself, then prints again | 0 hits on line 9 | Installing the second image replaced the child's first trace map. |
| `count` | Three distinct values printed on line 3 | 1 hit | The single-step trap after entering `visit` has a different adjusted PC. Looking up that PC misses the breakpoint waiting to be rearmed. |

The count replay checks rearming after the one recorded hit. The original
capture lacks the two stops missed by the tracer. A fresh live run should
report three hits on line 3.

## Making a scenario

Pass a single binary's JSON dump and an image description to `load` in
`src/statemachine/linux/tests/replay.rs`. The checked-in captures preserve the
wait records and marker boundaries. Timestamps, paths, actions and location
hints have been removed. The loader also accepts the complete single-launch
dump. Deserializing an `EventLog` itself would write another file on drop.

Use the corresponding `*.images.json` as a template. Set `root` to the launch
PID and `initial` to its image name. List each PID's subsequent images in exec
order under `execs`. The same image may appear more than once. Set `count` to
match the original run. Follow-exec is enabled.

Each image gives its load offset and maps source paths and line numbers to
arrays of link-time breakpoint addresses. Use the matching build's DWARF
statement rows (`objdump --dwarf=decodedline`) and Tarpaulin's trace-level
"Adding trace" messages to identify the relevant addresses. Subtract a known
link-time breakpoint address from the corresponding runtime trap address to
obtain the offset. Dumps omit unhit breakpoints, and a stop may represent a
completed step with no corresponding source line.

Move whole batches, or change the order of waits between markers, to exercise
other schedules. Replay derives fork and thread relationships even when the
child stops first. It checks that recorded waits are consumed and that stopped
tasks are resumed before their next wait. It models one launch without PID
reuse, assumes clone creates a thread, and uses synthetic instruction words.
It does not execute instructions or reconstruct a pre-exec image at a vfork
notification. Unsupported events fail explicitly.
