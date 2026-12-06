# wasm2flash

A compiler from WebAssembly to Flash: it turns a wasm module into a SWF whose
code is AVM2 bytecode. The SWFs run in [Ruffle](https://ruffle.rs) and in
Adobe Flash Player 32 (tested with the standalone debug projector).

It has been used to run two large Rust/C programs in Ruffle:

- [tinybrowser-as3](https://github.com/RoyWiggins/tinybrowser-as3): a web
  engine (html5ever, Stylo, Taffy, tiny-skia).
- [funkernel](https://github.com/RoyWiggins/funkernel): a Linux kernel
  ([unkernel](https://github.com/pithings/unkernel)) booting to a busybox
  shell.

## Pipeline

```
module.wasm ──tools/lower.sh (Binaryen)──▶ i32-only wasm ──wasm2flash──▶ module.swf
```

AVM2 has no 64-bit integers, so `tools/lower.sh` first runs Binaryen's
wasm2js passes. These lower every i64 operation to i32 ones and legalize the
import/export boundary: an i64 parameter becomes a (lo, hi) pair, and an i64
result returns lo, with hi read through `getTempRet0`. The glue provides those
helpers.

```
npm install binaryen            # wasm-opt
WASM_OPT=node_modules/.bin/wasm-opt tools/lower.sh in.wasm in32.wasm
cargo run --release -- in32.wasm out.swf
```

### Example

```
cd examples/hello
cargo build --release --target wasm32-wasip1
../../tools/lower.sh target/wasm32-wasip1/release/hello.wasm /tmp/hello32.wasm
cargo run --release --manifest-path ../../Cargo.toml -- /tmp/hello32.wasm hello.swf
ruffle hello.swf      # stdout shows up as trace() output
```

## How it compiles

- The wasm operand stack maps straight onto the AVM2 operand stack. Locals
  map to registers, which are zeroed on entry.
- Each wasm function becomes a method `f<index>` on one singleton object.
  Calls spill their arguments to scratch registers, so the receiver can go
  underneath them.
- Globals are instance slots.
- Linear memory is a little-endian `ByteArray` installed as
  `ApplicationDomain.domainMemory`, read and written with the Alchemy opcodes
  (`li8`…`lf64`, `si8`…`sf64`, `sxi8`/`sxi16`).
- `block`/`loop`/`if` become labels and jumps. `br_table` becomes
  `lookupswitch`. A compare followed by `br_if`/`if` fuses into a single
  `iflt`/`ifnge`/... branch.
- `call_indirect` goes through an Array of method closures (the table),
  filled from the element segments at boot.
- Data segments ship in a `DefineBinaryData` tag and are copied into memory
  at boot.
- i32 math uses the int ops (`add_i`, `multiply_i`: Ruffle wraps them like
  wasm). Unsigned ops go through `convert_u`. f32 rounds through memory
  unless you pass `--loose-f32`.
- `rotl`, `clz`, `ctz`, `popcnt`, `memory.copy`, `memory.fill`, saturating
  truncation and similar are small helper methods. `memory.copy` and long
  `memory.fill`s use native `ByteArray.writeBytes`.

Verifier details the compiler handles:

- Adobe's verifier requires the base class object to be the innermost scope
  at `newclass`, so the script initializer pushes it first (as ASC does).
- Instance slot ids are kept dense: unused ids get placeholder slots.

- Methods over 16 KiB get a do-nothing exception handler. Ruffle runs a
  dead-store elimination pass on each method when it is first called. That
  pass is a fixpoint analysis that takes minutes on huge methods, and it
  skips methods with exception handlers. For unkernel, this cut the time to
  a shell from 3 min 15 s to 30 s.
- `lookupswitch` needs a statically-typed int index, so a `convert_i` goes
  before it.
- Explicit slot ids on class (static) traits are rejected, so all state lives
  on an instance.
- Each class needs its own `cinit` method.

## Adobe Flash Player

Both demo programs run in Flash Player 32, and faster than in Ruffle, because
Flash JIT-compiles AVM2:

| | Flash Player 32 | Ruffle |
|---|---|---|
| unkernel: shell prompt | 8 s | 30 s |
| tinybrowser: first page painted | 3 s | 2.5 s |
| tinybrowser: one paint | 0.1–0.4 s | 0.2–1 s |

Notes:

- A local SWF can only read data from servers that serve a `crossdomain.xml`.
  To lift that for your own SWFs, add their folder to a file in
  `~/.macromedia/Flash_Player/#Security/FlashPlayerTrust/` (on Windows:
  `%APPDATA%\Macromedia\Flash Player\#Security\FlashPlayerTrust\`).

## Host modes

The glue (hand-assembled ABC in `src/glue*.rs`) provides the imports:

- **default**: WASI preview1 basics (stdout/stderr to `trace()`, clock,
  random, args/env empty), the Binaryen scratch helpers, and the `_start` or
  `_initialize` entry point.
- **tinybrowser** (picked automatically when the module exports
  `tbf_tab_new`): a browser UI with an address bar, back/forward/reload, a
  page bitmap with scrolling, link clicks, and networking through `URLLoader`.
- **`--host unkernel`**: a fiber scheduler for an Asyncify'd Linux kernel,
  WASI for its console, command line and initrd, device stubs, and a
  terminal. Options: `--initrd FILE --cmdline STR --ram-mib N
  --reserve-pages N`. See funkernel.
- **`--host term`**: a terminal and a fiber scheduler for interactive
  programs that implement their own system calls. The module imports a few
  `flash.fb_*` functions (terminal output, keys, clock, Ctrl-C, and four
  Asyncify'd ones: wait, yield, spawn a fiber, end a fiber) and exports its
  Asyncify buffers. `fb_sys` passes JSON system calls to the host: Flash
  OS's `fos.*` (`ExternalInterface`, when the player has them) or, when the
  SWF is loaded by another movie, that movie's bridge. Loaded that way it
  draws nothing; the parent drives it through `loader.content.w`
  (`t_embed`, `t_input`, `t_frame`). The contract is documented in
  `src/glue_term.rs`; its first user is flashbox (funkernel's `userland/`),
  a shell plus uutils, and Flash OS's terminal embeds it.

## Options

| Flag | Effect |
|---|---|
| `--no-compress` | write an uncompressed (FWS) SWF |
| `--loose-f32` | treat f32 as f64 (faster, not bit-exact) |
| `--no-fuse` | don't fuse compares into branches |

## Performance notes

Ruffle interprets AVM2. Function calls are the most expensive thing, so code
built for speed (`opt-level=3`, inlining) runs better than code built for
size. Emulated i64 math costs a call per operation; on the AVM2 side keep hot
code 32-bit where you can. Long-running calls need Ruffle's script limit
raised: `ruffle -m 100000 file.swf` on desktop, `maxExecutionDuration` on
the web. A host that yields back to Flash between frames (as the unkernel host does
through Asyncify) keeps the player responsive.

## License

MIT
