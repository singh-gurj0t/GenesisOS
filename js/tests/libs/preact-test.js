// Preact with hooks: rendering, state updates, effects, keyed lists.
var h = preact.h, render = preact.render, Fragment = preact.Fragment;
var useState = preactHooks.useState, useEffect = preactHooks.useEffect, useMemo = preactHooks.useMemo, useRef = preactHooks.useRef;
var root = document.createElement('div');
document.body.appendChild(root);

var log = [];
var setCount;
function Counter(props) {
    var state = useState(props.start);
    setCount = state[1];
    var doubled = useMemo(function () { return state[0] * 2; }, [state[0]]);
    var ref = useRef(0);
    ref.current++;
    useEffect(function () { log.push('effect ' + state[0]); }, [state[0]]);
    return h('p', { class: 'counter', 'data-n': state[0] }, 'count ', state[0], ' doubled ', doubled);
}
function List(props) {
    return h('ul', null, props.items.map(function (item) { return h('li', { key: item.id, style: { color: item.color } }, item.label); }));
}
function App(props) {
    return h(Fragment, null,
        h('h1', null, props.title),
        h(Counter, { start: 3 }),
        h(List, { items: props.items }),
        props.extra ? h('em', null, 'extra') : null);
}
var items = [{ id: 1, label: 'one', color: 'red' }, { id: 2, label: 'two', color: 'blue' }, { id: 3, label: 'three' }];
render(h(App, { title: 'Hello <Preact>', items: items }), root);
console.log('first: ' + serialize(root));
render(h(App, { title: 'Again', items: items.slice().reverse(), extra: true }), root);
console.log('second: ' + serialize(root));
setCount(10);
setTimeout(function () {
    console.log('after state: ' + serialize(root));
    console.log('effects: ' + log.join(', '));
}, 50);
