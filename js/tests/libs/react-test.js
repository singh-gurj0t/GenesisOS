// React 18 and React DOM (production builds): a component tree with
// state, effects, context, memo, refs and keyed lists, rendered with
// createRoot and flushSync.
var e = React.createElement;
var ThemeContext = React.createContext('light');
var log = [];
var setItems;

function Item(props) {
    return e('li', { className: 'item ' + props.theme, 'data-id': props.id }, props.label);
}
var MemoItem = React.memo(Item);

function List() {
    var state = React.useState([{ id: 'a', label: 'Apple' }, { id: 'b', label: 'Banana' }]);
    setItems = state[1];
    var theme = React.useContext(ThemeContext);
    var ref = React.useRef(null);
    React.useEffect(function () {
        log.push('effect ' + state[0].length + ' ' + (ref.current ? ref.current.nodeName : 'none'));
        return function () { log.push('cleanup ' + state[0].length); };
    }, [state[0].length]);
    React.useLayoutEffect(function () { log.push('layout'); }, []);
    return e('ul', { ref: ref }, state[0].map(function (item) { return e(MemoItem, { key: item.id, id: item.id, label: item.label, theme: theme }); }));
}

class Clock extends React.Component {
    constructor(props) { super(props); this.state = { ticks: 0 }; }
    componentDidMount() { log.push('mounted ' + this.props.name); }
    render() { return e('span', { title: this.props.name }, 'ticks: ' + this.state.ticks); }
}

function App() {
    return e(ThemeContext.Provider, { value: 'dark' },
        e('div', { id: 'app' }, e('h2', null, 'React ', React.version), e(List), e(Clock, { name: 'clock' }), e(React.Fragment, null, e('b', null, 'bold'), 'text')));
}

var container = document.createElement('div');
document.body.appendChild(container);
var root = ReactDOM.createRoot(container);
ReactDOM.flushSync(function () { root.render(e(App)); });
console.log('render: ' + serialize(container));
ReactDOM.flushSync(function () { setItems(function (list) { return list.concat([{ id: 'c', label: 'Cherry' }]).reverse(); }); });
console.log('update: ' + serialize(container));
setTimeout(function () {
    console.log('log: ' + log.join(', '));
    root.unmount();
    console.log('unmounted: ' + serialize(container));
}, 100);
