# JavaScript engine speed

The benchmark set in this folder, run by `js/examples/bench.rs`:

    cargo run -p genesis-js --release --example bench --target-dir <dir>

Each script runs three times in a fresh engine; the fastest run counts.
Times are milliseconds on the build machine (the HP Victus's i7-12650H,
Windows host, release build). The last column is the script's result,
which must stay the same.

## Before and after, measured back to back (1 Dec 2026)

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
