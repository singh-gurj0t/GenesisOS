// A small stand-in for a browser's DOM, enough for Preact and React DOM to
// render into, and `serialize` to read the result back as HTML. The same
// shim runs in Node and in Genesis's engine, so their outputs can be
// compared.
(function (global) {
    'use strict';
    var doc;

    function Node(type, name) {
        this.nodeType = type;
        this.nodeName = name;
        this.childNodes = [];
        this.parentNode = null;
        this.ownerDocument = doc;
        this._listeners = {};
    }
    Node.prototype = {
        get firstChild() { return this.childNodes[0] || null; },
        get lastChild() { return this.childNodes[this.childNodes.length - 1] || null; },
        get nextSibling() {
            if (!this.parentNode) return null;
            var list = this.parentNode.childNodes;
            return list[list.indexOf(this) + 1] || null;
        },
        get previousSibling() {
            if (!this.parentNode) return null;
            var list = this.parentNode.childNodes;
            return list[list.indexOf(this) - 1] || null;
        },
        get parentElement() { return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null; },
        appendChild: function (child) { return this.insertBefore(child, null); },
        insertBefore: function (child, ref) {
            if (child.nodeType === 11) {
                var kids = child.childNodes.slice();
                for (var i = 0; i < kids.length; i++) this.insertBefore(kids[i], ref);
                return child;
            }
            if (child.parentNode) child.parentNode.removeChild(child);
            var at = ref ? this.childNodes.indexOf(ref) : -1;
            if (at < 0) this.childNodes.push(child);
            else this.childNodes.splice(at, 0, child);
            child.parentNode = this;
            return child;
        },
        removeChild: function (child) {
            var at = this.childNodes.indexOf(child);
            if (at >= 0) this.childNodes.splice(at, 1);
            child.parentNode = null;
            return child;
        },
        replaceChild: function (child, old) {
            this.insertBefore(child, old);
            return this.removeChild(old);
        },
        contains: function (other) {
            for (var n = other; n; n = n.parentNode) if (n === this) return true;
            return false;
        },
        get textContent() {
            if (this.nodeType === 3 || this.nodeType === 8) return this.data;
            return this.childNodes.map(function (c) { return c.textContent; }).join('');
        },
        set textContent(value) {
            if (this.nodeType === 3 || this.nodeType === 8) { this.data = String(value); return; }
            this.childNodes.forEach(function (c) { c.parentNode = null; });
            this.childNodes = [];
            if (value !== '' && value != null) this.appendChild(doc.createTextNode(String(value)));
        },
        addEventListener: function (type, f) { (this._listeners[type] = this._listeners[type] || []).push(f); },
        removeEventListener: function (type, f) {
            var list = this._listeners[type] || [];
            var at = list.indexOf(f);
            if (at >= 0) list.splice(at, 1);
        },
        dispatchEvent: function (event) {
            event.target = event.target || this;
            for (var n = this; n; n = n.parentNode) {
                event.currentTarget = n;
                (n._listeners[event.type] || []).slice().forEach(function (f) { f.call(n, event); });
                if (!event.bubbles || event._stopped) break;
            }
            return !event.defaultPrevented;
        },
    };

    function Element(name) {
        Node.call(this, 1, name.toUpperCase());
        this.tagName = this.nodeName;
        this.localName = name.toLowerCase();
        this.namespaceURI = 'http://www.w3.org/1999/xhtml';
        this._attrs = {};
        this.style = {};
    }
    Element.prototype = Object.create(Node.prototype);
    Element.prototype.constructor = Element;
    Element.prototype.setAttribute = function (k, v) { this._attrs[k] = String(v); };
    Element.prototype.setAttributeNS = function (ns, k, v) { this._attrs[k] = String(v); };
    Element.prototype.getAttribute = function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, k) ? this._attrs[k] : null; };
    Element.prototype.hasAttribute = function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, k); };
    Element.prototype.removeAttribute = function (k) { delete this._attrs[k]; };
    Element.prototype.removeAttributeNS = function (ns, k) { delete this._attrs[k]; };
    Object.defineProperty(Element.prototype, 'className', {
        get: function () { return this.getAttribute('class') || ''; },
        set: function (v) { this.setAttribute('class', v); },
    });
    Object.defineProperty(Element.prototype, 'id', {
        get: function () { return this.getAttribute('id') || ''; },
        set: function (v) { this.setAttribute('id', v); },
    });
    Object.defineProperty(Element.prototype, 'innerHTML', {
        get: function () { return this.childNodes.map(serialize).join(''); },
        set: function (v) { this.textContent = ''; if (v) this.appendChild(doc.createTextNode('[html:' + v + ']')); },
    });
    Object.defineProperty(Element.prototype, 'children', { get: function () { return this.childNodes.filter(function (c) { return c.nodeType === 1; }); } });

    function Text(data) { Node.call(this, 3, '#text'); this.data = data; }
    Text.prototype = Object.create(Node.prototype);
    Object.defineProperty(Text.prototype, 'nodeValue', { get: function () { return this.data; }, set: function (v) { this.data = String(v); } });
    function Comment(data) { Node.call(this, 8, '#comment'); this.data = data; }
    Comment.prototype = Object.create(Node.prototype);
    function Fragment() { Node.call(this, 11, '#document-fragment'); }
    Fragment.prototype = Object.create(Node.prototype);

    function escapeText(s) { return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;'); }
    function serialize(node) {
        if (node.nodeType === 3) return escapeText(node.data);
        if (node.nodeType === 8) return '<!--' + node.data + '-->';
        if (node.nodeType === 11 || node.nodeType === 9) return node.childNodes.map(serialize).join('');
        var attrs = Object.keys(node._attrs).sort().map(function (k) { return ' ' + k + '="' + node._attrs[k].replace(/"/g, '&quot;') + '"'; }).join('');
        var style = Object.keys(node.style).filter(function (k) { return node.style[k] !== '' && node.style[k] != null && typeof node.style[k] !== 'function'; }).sort().map(function (k) { return k + ':' + node.style[k]; }).join(';');
        if (style) attrs += ' style="' + style + '"';
        var props = ['value', 'checked'].filter(function (k) { return Object.prototype.hasOwnProperty.call(node, k); }).map(function (k) { return ' [' + k + '=' + node[k] + ']'; }).join('');
        return '<' + node.localName + attrs + props + '>' + node.childNodes.map(serialize).join('') + '</' + node.localName + '>';
    }

    function Document() {
        Node.call(this, 9, '#document');
    }
    Document.prototype = Object.create(Node.prototype);
    Document.prototype.createElement = function (name) { return new Element(name); };
    Document.prototype.createElementNS = function (ns, name) { var e = new Element(name); e.namespaceURI = ns; return e; };
    Document.prototype.createTextNode = function (data) { return new Text(String(data)); };
    Document.prototype.createComment = function (data) { return new Comment(String(data)); };
    Document.prototype.createDocumentFragment = function () { return new Fragment(); };
    Document.prototype.getElementById = function (id) {
        function find(n) {
            if (n.nodeType === 1 && n.getAttribute('id') === id) return n;
            for (var i = 0; i < n.childNodes.length; i++) { var f = find(n.childNodes[i]); if (f) return f; }
            return null;
        }
        return find(this);
    };
    doc = new Document();
    doc.ownerDocument = null;
    var html = doc.appendChild(new Element('html'));
    doc.documentElement = html;
    doc.head = html.appendChild(new Element('head'));
    doc.body = html.appendChild(new Element('body'));
    doc.defaultView = global;
    doc.activeElement = doc.body;

    function Event(type, init) {
        this.type = type;
        this.bubbles = !!(init && init.bubbles);
        this.defaultPrevented = false;
        this.timeStamp = 0;
    }
    Event.prototype.preventDefault = function () { this.defaultPrevented = true; };
    Event.prototype.stopPropagation = function () { this._stopped = true; };

    global.window = global;
    global.self = global;
    global.document = doc;
    Object.defineProperty(global, 'navigator', { value: { userAgent: 'dom-shim' }, writable: true, configurable: true });
    global.Node = Node;
    global.Element = Element;
    global.HTMLElement = Element;
    global.HTMLIFrameElement = function HTMLIFrameElement() {};
    global.Text = Text;
    global.Event = Event;
    global.serialize = serialize;
    // Same scheduling in both engines: no setImmediate or MessageChannel.
    try { delete global.setImmediate; } catch (e) {}
    try { delete global.MessageChannel; } catch (e) {}
})(this);
