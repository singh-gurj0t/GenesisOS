// Runs scripts in Node the way a browser runs <script>s: one after another
// in the global scope (top-level `this` is the global object, no CommonJS
// `module`), printing what they log. For comparing Genesis's engine with
// V8 on the same files.
//
//   node js/tools/run-in-node.js a.js b.js ...
const vm = require('vm');
const fs = require('fs');
for (const file of process.argv.slice(2)) {
    vm.runInThisContext(fs.readFileSync(file, 'utf8'), { filename: file });
}
