# JavaScript engine speed

The benchmark set in this folder, run by `js/examples/bench.rs`:

    cargo run -p genesis-js --release --example bench --target-dir <dir>

Each script runs three times in a fresh engine; the fastest run counts.
Times are milliseconds on the build machine (the HP Victus's i7-12650H,
Windows host, release build). The last column is the script's result,
which must stay the same.

The laptop's cores differ: the same build runs about 1.5 times slower on
its efficient cores than on its performance cores, and Windows moves a
program between them. So the second round below was measured with each
run pinned to one performance core (`start /affinity 40`), the engines
taking turns.

## Second round: cheaper calls, objects and array methods (1 Dec 2026, evening)

"Old" is the tree-walking interpreter; "main" is the bytecode engine as
merged (part 35, on main at 7c12ab4); "new" is this round. Main and new
are the best of three runs each, taking turns; old ran once (its strings
benchmark takes three minutes a run, so it isn't repeated here: 169,918 ms
in the table further down).

| benchmark  |   old ms | main ms | new ms | new vs main | new vs old | result   |
|------------|---------:|--------:|-------:|------------:|-----------:|----------|
| arrays     |   1100.1 |   475.3 |  213.8 |       2.22x |       5.1x | 29726    |
| calls      |    820.6 |    92.1 |   55.5 |       1.66x |      14.8x | 25       |
| closures   |    546.4 |   182.2 |  108.0 |       1.69x |       5.1x | 50000    |
| json       |   2404.4 |   103.1 |  100.8 |       1.02x |      23.9x | 2267185  |
| loops      |   2328.3 |   294.3 |  202.3 |       1.45x |      11.5x | 253443   |
| objects    |    957.3 |   271.7 |  174.4 |       1.56x |       5.5x | 704500   |
| properties |   2195.3 |   349.9 |  223.5 |       1.57x |       9.8x | 16400147 |
| regex      |   1265.2 |    84.3 |   83.2 |       1.01x |      15.2x | 342940   |
| strings    |        - |   107.7 |  103.7 |       1.04x |    ~1640x  | 1118448  |
| total      |        - |  1960.6 | 1265.2 |       1.55x |     ~143x  |          |

What changed:

- The instruction loop is split: a small loop does the common
  instructions (and the quick cases of a few more) and leaves the rest to a
  function out of line. The compiler now keeps the loop's state in
  registers, which it didn't manage in the one big loop.
- Calls are cheaper: frames are built where they go (not built and then
  copied), the registers are filled in one pass, and returning drops the
  frame in place. Native code calling a script's function puts the
  arguments straight into its registers.
- Writing a register skips the drop when the old value was a number or the
  like, and an object's count is kept up inline.
- Objects keep up to four property values inside themselves (one
  allocation, not two), and are freed the moment nothing refers to them:
  the cycle collector's list no longer holds them (it held them by `Weak`,
  which kept their memory until the next collection). Freeing a chain of
  objects no longer allocates.
- The array methods that call back (`forEach`, `map`, `filter`, `some`,
  `every`, `findIndex`, `reduce`, and `sort` with a comparison) loop in
  native code. Calls nested too deep decline, and the self-hosted loops in
  prelude.js take over, so recursion through `map` still goes as deep as
  before.
- `for`/`while` loops with a simple test test at the bottom (one jump an
  iteration, not two); `new` remembers where constructors keep
  `prototype`; for-in stops at prototypes with nothing enumerable.

Still short of 10x against the old interpreter: arrays, closures and
objects (about 5x), and properties (9.8x). What's left there is mostly
calls (about 40 ns each), reference counting, and allocation: about a third
of closures' and objects' time is in Windows' heap, which Genesis's own
allocator (power-of-two free lists) should beat.

Setting up an engine (`js/examples/startup.rs`: the built-ins, and
compiling and running prelude.js) takes 1.2 ms, the same as before.

## First round: before and after, measured back to back (1 Dec 2026)

"Before" is the tree-walking interpreter (the `js/` of commit 6eb61fd,
built on its own with the same `bench.rs`); "after" is the bytecode engine
(the faster of two runs, made just before and just after the old one, so
both saw the same machine).

| benchmark  | before ms | after ms | speed-up | result   |
|------------|----------:|---------:|---------:|----------|
| arrays     |    1142.6 |    484.6 |     2.4x | 29726    |
| calls      |     857.0 |     92.8 |     9.2x | 25       |
| closures   |     560.2 |    184.7 |     3.0x | 50000    |
| json       |    2502.5 |    104.6 |    23.9x | 2267185  |
| loops      |    2367.0 |    292.1 |     8.1x | 253443   |
| objects    |     964.0 |    274.3 |     3.5x | 704500   |
| properties |    2085.3 |    341.8 |     6.1x | 16400147 |
| regex      |    1403.2 |     85.1 |    16.5x | 342940   |
| strings    |  169918.0 |    104.1 |  1632.3x | 1118448  |
| total      |  181799.8 |   1964.1 |    92.6x |          |

About 93 times faster in all. Six of the nine are still short of 10x:
arrays, closures and objects most of all. Their time goes to allocation
(an object is 104 bytes, and every closure, environment and array is its
own allocation), reference counting, and the callbacks that array methods
make (self-hosted in `builtins/prelude.js`).

The laptop's speed drifts between runs hours apart: earlier the same day
the old engine measured 176.7 s in all (the first table below) and the new
one 1646 ms, both on a busier machine. So compare numbers only within one
table. The new engine was about 20% slower in this run than in that
earlier one. That may be the machine, or a cost of the last changes
(closures and small environments stored inline). A profiler would tell.

## Earlier: the tree-walking interpreter alone (1 Dec 2026, morning)

| benchmark  |       ms | result   |
|------------|---------:|----------|
| arrays     |   1474.7 | 29726    |
| calls      |   1159.1 | 25       |
| closures   |    946.6 | 50000    |
| json       |   3670.9 | 2267185  |
| loops      |   3434.0 | 253443   |
| objects    |   1899.9 | 704500   |
| properties |   3127.2 | 16400147 |
| regex      |   1635.0 | 342940   |
| strings    | 159369.2 | 1118448  |
| total      | 176716.6 |          |
