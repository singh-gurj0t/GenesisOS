// Built-ins written in JavaScript: the array methods that call back into
// scripts. Running them as bytecode means their callbacks are ordinary
// calls inside the VM (no nesting on the program's stack), and quick.
// `$` holds the engine's helpers.
(function ($) {
    'use strict';
    var define = $.define, toLength = $.toLength, toInteger = $.toInteger, typeError = $.typeError;
    // Native loops for the common methods: they call back from native code,
    // so deep down (calls nested too deep) they decline, returning
    // undefined, and the loops here do the work.
    var forEachLoop = $.forEachLoop, mapLoop = $.mapLoop, filterLoop = $.filterLoop, someLoop = $.someLoop;
    var findIndexLoop = $.findIndexLoop, reduceLoop = $.reduceLoop, nativeSort = $.mergeSort;
    var ArrayProto = Array.prototype;

    function callable(f) {
        if (typeof f !== 'function') typeError(String(f) + ' is not a function');
    }

    function forEach(callbackfn, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        if (forEachLoop(O, len, callbackfn, thisArg)) return;
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) {
            if (k in O) (direct ? callbackfn(O[k], k, O) : callbackfn.call(thisArg, O[k], k, O));
        }
    }
    define(ArrayProto, 'forEach', forEach);

    define(ArrayProto, 'map', function map(callbackfn, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var direct = thisArg === undefined;
        var A = $.arraySpeciesCreate(O, len);
        if (mapLoop(O, len, callbackfn, thisArg, A) !== undefined) return A;
        for (var k = 0; k < len; k++) {
            if (k in O) A[k] = (direct ? callbackfn(O[k], k, O) : callbackfn.call(thisArg, O[k], k, O));
        }
        return A;
    });

    define(ArrayProto, 'filter', function filter(callbackfn, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var direct = thisArg === undefined;
        var A = $.arraySpeciesCreate(O, 0), to = 0;
        if (filterLoop(O, len, callbackfn, thisArg, A) !== undefined) return A;
        for (var k = 0; k < len; k++) {
            if (k in O) {
                var v = O[k];
                if ((direct ? callbackfn(v, k, O) : callbackfn.call(thisArg, v, k, O))) A[to++] = v;
            }
        }
        return A;
    });

    define(ArrayProto, 'some', function some(callbackfn, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var r = someLoop(O, len, callbackfn, thisArg, false);
        if (r !== undefined) return r;
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) {
            if (k in O && (direct ? callbackfn(O[k], k, O) : callbackfn.call(thisArg, O[k], k, O))) return true;
        }
        return false;
    });

    define(ArrayProto, 'every', function every(callbackfn, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var r = someLoop(O, len, callbackfn, thisArg, true);
        if (r !== undefined) return !r;
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) {
            if (k in O && !(direct ? callbackfn(O[k], k, O) : callbackfn.call(thisArg, O[k], k, O))) return false;
        }
        return true;
    });

    define(ArrayProto, 'find', function find(predicate, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(predicate);
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) {
            var v = O[k];
            if ((direct ? predicate(v, k, O) : predicate.call(thisArg, v, k, O))) return v;
        }
        return undefined;
    });

    define(ArrayProto, 'findIndex', function findIndex(predicate, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(predicate);
        var r = findIndexLoop(O, len, predicate, thisArg);
        if (r !== undefined) return r;
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) {
            if ((direct ? predicate(O[k], k, O) : predicate.call(thisArg, O[k], k, O))) return k;
        }
        return -1;
    });

    define(ArrayProto, 'findLast', function findLast(predicate, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(predicate);
        var direct = thisArg === undefined;
        for (var k = len - 1; k >= 0; k--) {
            var v = O[k];
            if ((direct ? predicate(v, k, O) : predicate.call(thisArg, v, k, O))) return v;
        }
        return undefined;
    });

    define(ArrayProto, 'findLastIndex', function findLastIndex(predicate, thisArg) {
        var O = Object(this), len = toLength(O.length);
        callable(predicate);
        var direct = thisArg === undefined;
        for (var k = len - 1; k >= 0; k--) {
            if ((direct ? predicate(O[k], k, O) : predicate.call(thisArg, O[k], k, O))) return k;
        }
        return -1;
    });

    define(ArrayProto, 'reduce', function reduce(callbackfn, initialValue) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var k = 0, acc;
        if (arguments.length >= 2) {
            acc = initialValue;
        } else {
            while (k < len && !(k in O)) k++;
            if (k >= len) typeError('Reduce of empty array with no initial value');
            acc = O[k++];
        }
        var r = reduceLoop(O, len, callbackfn, k, acc);
        if (r !== undefined) return r[0];
        for (; k < len; k++) {
            if (k in O) acc = callbackfn(acc, O[k], k, O);
        }
        return acc;
    });

    define(ArrayProto, 'reduceRight', function reduceRight(callbackfn, initialValue) {
        var O = Object(this), len = toLength(O.length);
        callable(callbackfn);
        var k = len - 1, acc;
        if (arguments.length >= 2) {
            acc = initialValue;
        } else {
            while (k >= 0 && !(k in O)) k--;
            if (k < 0) typeError('Reduce of empty array with no initial value');
            acc = O[k--];
        }
        for (; k >= 0; k--) {
            if (k in O) acc = callbackfn(acc, O[k], k, O);
        }
        return acc;
    });

    function flatInto(target, source, depth, mapper, thisArg) {
        var len = toLength(source.length);
        for (var k = 0; k < len; k++) {
            if (!(k in source)) continue;
            var v = source[k];
            if (mapper) v = mapper.call(thisArg, v, k, source);
            if (depth > 0 && Array.isArray(v)) flatInto(target, v, depth - 1);
            else target.push(v);
        }
        return target;
    }

    define(ArrayProto, 'flatMap', function flatMap(callbackfn, thisArg) {
        var O = Object(this);
        callable(callbackfn);
        return flatInto($.arraySpeciesCreate(O, 0), O, 1, callbackfn, thisArg);
    });

    // A stable merge sort with the script's comparison.
    function mergeSort(a, compare) {
        var n = a.length;
        if (n < 2) return a;
        var b = new Array(n);
        for (var width = 1; width < n; width *= 2) {
            for (var lo = 0; lo < n; lo += 2 * width) {
                var mid = lo + width < n ? lo + width : n;
                var hi = lo + 2 * width < n ? lo + 2 * width : n;
                var i = lo, j = mid, k = lo;
                while (i < mid && j < hi) {
                    var c = compare(a[j], a[i]);
                    if (c < 0) b[k++] = a[j++];
                    else b[k++] = a[i++];
                }
                while (i < mid) b[k++] = a[i++];
                while (j < hi) b[k++] = a[j++];
            }
            var t = a; a = b; b = t;
        }
        return a;
    }

    function sortValues(O, comparefn) {
        var len = toLength(O.length), values = [], holes = 0, undefs = 0;
        for (var k = 0; k < len; k++) {
            if (k in O) {
                var v = O[k];
                if (v === undefined) undefs++;
                else values.push(v);
            } else {
                holes++;
            }
        }
        // mergeSort only asks whether the result is below 0, which NaN
        // isn't: the comparison can be called directly.
        values = nativeSort(values, comparefn) || mergeSort(values, comparefn);
        for (var u = 0; u < undefs; u++) values.push(undefined);
        return { values: values, holes: holes };
    }

    define(ArrayProto, 'sort', function sort(comparefn) {
        if (comparefn !== undefined) callable(comparefn);
        var O = Object(this);
        if (comparefn === undefined) return $.sortDefault(O);
        var sorted = sortValues(O, comparefn), values = sorted.values, k;
        for (k = 0; k < values.length; k++) O[k] = values[k];
        for (var h = 0; h < sorted.holes; h++, k++) delete O[k];
        return O;
    });

    define(ArrayProto, 'toSorted', function toSorted(comparefn) {
        if (comparefn !== undefined) callable(comparefn);
        var O = Object(this), len = toLength(O.length), A = new Array(len);
        for (var k = 0; k < len; k++) A[k] = O[k];
        if (comparefn === undefined) return $.sortDefault(A);
        var values = sortValues(A, comparefn).values;
        for (k = 0; k < values.length; k++) A[k] = values[k];
        return A;
    });

    define(Array, 'from', function from(items, mapfn, thisArg) {
        var C = this, mapping = mapfn !== undefined, A, k = 0;
        if (mapping) callable(mapfn);
        var useCtor = $.isConstructor(C) && C !== Array;
        if (items == null) typeError(String(items) + ' is not iterable');
        var iter = items[Symbol.iterator];
        if (iter != null) {
            A = useCtor ? new C() : [];
            if (!useCtor && !mapping && Array.isArray(items) && iter === ArrayProto.values) {
                for (; k < items.length; k++) A[k] = items[k];
                return A;
            }
            for (var v of items) {
                A[k] = mapping ? mapfn.call(thisArg, v, k) : v;
                k++;
            }
            A.length = k;
            return A;
        }
        var arrayLike = Object(items), len = toLength(arrayLike.length);
        A = useCtor ? new C(len) : new Array(len);
        for (; k < len; k++) {
            var value = arrayLike[k];
            A[k] = mapping ? mapfn.call(thisArg, value, k) : value;
        }
        A.length = len;
        return A;
    });

    define(Array, 'fromAsync', async function fromAsync(items, mapfn, thisArg) {
        var A = [], k = 0;
        if (items[Symbol.asyncIterator] != null) {
            for await (var v of items) A.push(mapfn ? await mapfn.call(thisArg, v, k++) : v);
        } else {
            for (var w of Array.from(items)) {
                w = await w;
                A.push(mapfn ? await mapfn.call(thisArg, w, k++) : w);
            }
        }
        return A;
    });

    // Typed arrays share the callback methods.
    var TypedArrayProto = Object.getPrototypeOf(Int8Array.prototype);
    ['forEach', 'some', 'every', 'find', 'findIndex', 'findLast', 'findLastIndex', 'reduce', 'reduceRight'].forEach(function (name) {
        define(TypedArrayProto, name, ArrayProto[name]);
    });
    define(TypedArrayProto, 'map', function map(callbackfn, thisArg) {
        var len = this.length, A = new this.constructor(len);
        callable(callbackfn);
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) A[k] = (direct ? callbackfn(this[k], k, this) : callbackfn.call(thisArg, this[k], k, this));
        return A;
    });
    define(TypedArrayProto, 'filter', function filter(callbackfn, thisArg) {
        var len = this.length, kept = [];
        callable(callbackfn);
        var direct = thisArg === undefined;
        for (var k = 0; k < len; k++) if ((direct ? callbackfn(this[k], k, this) : callbackfn.call(thisArg, this[k], k, this))) kept.push(this[k]);
        return new this.constructor(kept);
    });
    define(TypedArrayProto, 'sort', function sort(comparefn) {
        if (comparefn === undefined) return $.sortDefault(this);
        callable(comparefn);
        var values = sortValues(this, comparefn).values;
        for (var k = 0; k < values.length; k++) this[k] = values[k];
        return this;
    });
    define(TypedArrayProto, 'toSorted', function toSorted(comparefn) {
        var copy = new this.constructor(this);
        return copy.sort(comparefn);
    });

    // Map.groupBy.
    define(Map, 'groupBy', function groupBy(items, callbackfn) {
        callable(callbackfn);
        var map = new Map(), k = 0;
        for (var v of items) {
            var key = callbackfn(v, k++);
            var list = map.get(key);
            if (list === undefined) map.set(key, [v]);
            else list.push(v);
        }
        return map;
    });
});
