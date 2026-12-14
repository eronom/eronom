// Eronom Reactive Runtime - Fine-Grained Reactivity
// Pure reactive graph, dependency tracking, zero-polling DOM bindings

import { createHotContext, showError, clearError } from './hmr.js';

export const BROWSER = typeof document !== 'undefined';

// --- HMR State Store ---
const hot = typeof import.meta !== 'undefined' && import.meta.hot
  ? import.meta.hot
  : createHotContext('/modules/erm/runtime.js');

const getHmrState = (name) => {
  return hot?.data?.states?.[name];
};

const setHmrState = (name, val) => {
  if (hot) {
    hot.data.states = hot.data.states || {};
    hot.data.states[name] = val;
  }
};

const clearHmrState = () => {
  if (hot?.data) {
    hot.data.states = {};
  }
};

export function escapeHtml(val) {
  if (val === null || val === undefined) return '';
  return String(val)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

// --- Reactive Graph Core ---
const equalFn = (a, b) => a === b;
export const CLEAN = 0;
export const MAYBE_DIRTY = 1;
export const DIRTY = 2;
export const STALE = 2;

let Listener = null;
let Owner = null;
let Updates = null;
let Effects = null;
let ExecCount = 0;

export function getListener() {
  return Listener;
}

export function getOwner() {
  return Owner;
}

export function untrack(fn) {
  const prev = Listener;
  Listener = null;
  try {
    return fn();
  } finally {
    Listener = prev;
  }
}

export function onCleanup(fn) {
  if (Owner === null) return fn;
  if (Owner.cleanups === null) Owner.cleanups = [fn];
  else Owner.cleanups.push(fn);
  return fn;
}

function cleanNode(node) {
  let i;
  if (node.sources) {
    while (node.sources.length) {
      const source = node.sources.pop();
      const index = node.sourceSlots.pop();
      const obs = source.observers;
      if (obs && obs.length) {
        const n = obs.pop();
        const s = source.observerSlots.pop();
        if (index < obs.length) {
          n.sourceSlots[s] = index;
          obs[index] = n;
          source.observerSlots[index] = s;
        }
      }
    }
  }
  if (node.owned) {
    for (i = 0; i < node.owned.length; i++) cleanNode(node.owned[i]);
    node.owned = null;
  }
  if (node.cleanups) {
    for (i = 0; i < node.cleanups.length; i++) {
      try {
        node.cleanups[i]();
      } catch (err) {
        handleError(err);
      }
    }
    node.cleanups = null;
  }
  node.state = 0;
}

function handleError(err) {
  console.error("[Reactivity Error]", err);
  showError({
    type: 'Reactivity Error',
    file: 'runtime.js',
    title: err?.name || 'Error',
    message: err?.message || String(err),
    stack: err?.stack || ''
  });
}

function runUpdates(fn, init) {
  if (Updates) return fn();
  let wait = false;
  if (!init) Updates = [];
  if (Effects) wait = true;
  else Effects = [];
  ExecCount++;
  try {
    const res = fn();
    completeUpdates(wait);
    return res;
  } catch (err) {
    if (!wait) Effects = null;
    Updates = null;
    handleError(err);
  } finally {
    if (!wait && !Updates) Effects = null;
  }
}

function completeUpdates(wait) {
  if (Updates) {
    const q = Updates;
    Updates = null;
    for (let i = 0; i < q.length; i++) {
      if (q[i].state) updateComputation(q[i]);
    }
  }
  if (wait) return;
  const resEffects = Effects;
  Effects = null;
  if (resEffects && resEffects.length) {
    runUpdates(() => {
      for (let i = 0; i < resEffects.length; i++) {
        if (resEffects[i].state) updateComputation(resEffects[i]);
      }
    }, false);
  }
}

function runComputation(node, value, time) {
  let nextValue;
  const owner = Owner;
  const listener = Listener;
  Listener = Owner = node;
  try {
    nextValue = node.fn(value);
  } catch (err) {
    node.state = STALE;
    if (node.owned) node.owned.forEach(cleanNode);
    node.owned = null;
    node.updatedAt = time + 1;
    return handleError(err);
  } finally {
    Listener = listener;
    Owner = owner;
  }
  if (!node.updatedAt || node.updatedAt <= time) {
    if (node.updatedAt != null && 'observers' in node) {
      writeSignal(node, nextValue, true);
    } else {
      node.value = nextValue;
    }
    node.updatedAt = time;
  }
}

function updateComputation(node) {
  if (!node.fn) return;
  if (node.state === MAYBE_DIRTY) {
    if (node.sources) {
      for (let i = 0; i < node.sources.length; i++) {
        const source = node.sources[i];
        if (source.fn) {
          if (source.state) updateComputation(source);
          if (node.state === DIRTY) break;
        }
      }
    }
  }
  if (node.state === CLEAN) return;
  cleanNode(node);
  const time = ExecCount;
  runComputation(node, node.value, time);
}

function createComputation(fn, init, pure, state = STALE, options) {
  const c = {
    fn,
    state,
    updatedAt: null,
    owned: null,
    sources: null,
    sourceSlots: null,
    cleanups: null,
    value: init,
    owner: Owner,
    context: Owner ? Owner.context : null,
    pure,
    name: options?.name
  };

  if (Owner) {
    if (!Owner.owned) Owner.owned = [c];
    else Owner.owned.push(c);
  }

  return c;
}

export function readSignal() {
  if (this.sources && this.state) {
    const updates = Updates;
    Updates = null;
    runUpdates(() => updateComputation(this), false);
    Updates = updates;
  }
  if (Listener) {
    const sSlot = this.observers ? this.observers.length : 0;
    if (!Listener.sources) {
      Listener.sources = [this];
      Listener.sourceSlots = [sSlot];
    } else {
      Listener.sources.push(this);
      Listener.sourceSlots.push(sSlot);
    }
    if (!this.observers) {
      this.observers = [Listener];
      this.observerSlots = [Listener.sources.length - 1];
    } else {
      this.observers.push(Listener);
      this.observerSlots.push(Listener.sources.length - 1);
    }
  }
  return this.value;
}

export function writeSignal(node, value, isComp) {
  let current = node.value;
  if (!node.comparator || !node.comparator(current, value)) {
    node.value = value;
    if (node.observers && node.observers.length) {
      runUpdates(() => {
        for (let i = 0; i < node.observers.length; i++) {
          const o = node.observers[i];
          if (!o.state) {
            if (o.pure) Updates.push(o);
            else Effects.push(o);
            if (o.observers) markDownstream(o);
          }
          o.state = DIRTY;
        }
      }, false);
    }
  }
  return value;
}

function markDownstream(node) {
  if (!node.observers) return;
  for (let i = 0; i < node.observers.length; i++) {
    const o = node.observers[i];
    if (!o.state) {
      o.state = MAYBE_DIRTY;
      if (o.pure) Updates.push(o);
      else Effects.push(o);
      if (o.observers) markDownstream(o);
    }
  }
}

export function createSignal(value, options) {
  const comparator = options?.equals === false ? () => false : (options?.equals || equalFn);
  const s = {
    value,
    observers: null,
    observerSlots: null,
    comparator,
    name: options?.name
  };

  const setter = (next) => {
    if (typeof next === 'function') {
      next = next(s.value);
    }
    return writeSignal(s, next);
  };

  return [readSignal.bind(s), setter];
}

export function createRoot(fn, detachedOwner) {
  const listener = Listener;
  const owner = Owner;
  const root = {
    owned: null,
    cleanups: null,
    context: detachedOwner !== undefined ? detachedOwner?.context : (owner ? owner.context : null),
    owner: detachedOwner !== undefined ? detachedOwner : owner
  };
  Owner = root;
  Listener = null;
  try {
    return runUpdates(() => fn(() => cleanNode(root)), true);
  } finally {
    Owner = owner;
    Listener = listener;
  }
}

export function createEffect(fn, value, options) {
  const c = createComputation(fn, value, false, STALE, options);
  if (Effects) Effects.push(c);
  else updateComputation(c);
}

export function createRenderEffect(fn, value, options) {
  const c = createComputation(fn, value, false, STALE, options);
  updateComputation(c);
}

export function createMemo(fn, value, options) {
  const c = createComputation(fn, value, true, 0, options);
  c.observers = null;
  c.observerSlots = null;
  c.comparator = options?.equals === false ? () => false : (options?.equals || equalFn);
  updateComputation(c);
  return readSignal.bind(c);
}

export function onMount(fn) {
  createEffect(() => untrack(fn));
}

export function batch(fn) {
  return runUpdates(fn, false);
}

// --- Keyed Array Reconciliation (mapArray) ---
const FALLBACK = Symbol("fallback");

export function mapArray(listAccessor, mapFn, options = {}) {
  let items = [];
  let mapped = [];
  let disposers = [];
  let len = 0;
  let indexes = mapFn.length > 1 ? [] : null;

  onCleanup(() => {
    for (let i = 0; i < disposers.length; i++) disposers[i]();
  });

  return () => {
    let newItems = listAccessor() || [];
    let newLen = newItems.length;

    return untrack(() => {
      let newIndices;
      let newIndicesNext;
      let temp;
      let tempdisposers;
      let tempIndexes;
      let start = 0;
      let end = 0;
      let newEnd = 0;
      let item;

      if (newLen === 0) {
        if (len !== 0) {
          for (let i = 0; i < disposers.length; i++) disposers[i]();
          disposers = [];
          items = [];
          mapped = [];
          len = 0;
          if (indexes) indexes = [];
        }
        if (options.fallback) {
          items = [FALLBACK];
          mapped[0] = createRoot(disposer => {
            disposers[0] = disposer;
            return options.fallback();
          });
          len = 1;
        }
      } else if (len === 0) {
        mapped = new Array(newLen);
        for (let j = 0; j < newLen; j++) {
          items[j] = newItems[j];
          mapped[j] = createRoot(mapper.bind(null, j, newItems[j]));
        }
        len = newLen;
      } else {
        temp = new Array(newLen);
        tempdisposers = new Array(newLen);
        if (indexes) tempIndexes = new Array(newLen);

        // skip common prefix
        for (
          start = 0, end = Math.min(len, newLen);
          start < end && items[start] === newItems[start];
          start++
        );

        // common suffix
        for (
          end = len - 1, newEnd = newLen - 1;
          end >= start && newEnd >= start && items[end] === newItems[newEnd];
          end--, newEnd--
        ) {
          temp[newEnd] = mapped[end];
          tempdisposers[newEnd] = disposers[end];
          if (indexes) tempIndexes[newEnd] = indexes[end];
        }

        newIndices = new Map();
        newIndicesNext = new Array(newEnd + 1);
        for (let j = newEnd; j >= start; j--) {
          item = newItems[j];
          let i = newIndices.get(item);
          newIndicesNext[j] = i === undefined ? -1 : i;
          newIndices.set(item, j);
        }

        for (let i = start; i <= end; i++) {
          item = items[i];
          let j = newIndices.get(item);
          if (j !== undefined && j !== -1) {
            temp[j] = mapped[i];
            tempdisposers[j] = disposers[i];
            if (indexes) tempIndexes[j] = indexes[i];
            j = newIndicesNext[j];
            newIndices.set(item, j);
          } else {
            disposers[i]();
          }
        }

        for (let j = start; j < newLen; j++) {
          if (j in temp) {
            mapped[j] = temp[j];
            disposers[j] = tempdisposers[j];
            if (indexes) {
              indexes[j] = tempIndexes[j];
              indexes[j](j);
            }
          } else {
            mapped[j] = createRoot(mapper.bind(null, j, newItems[j]));
          }
        }

        mapped = mapped.slice(0, (len = newLen));
        items = newItems.slice(0);
      }
      return mapped;
    });
  };

  function mapper(j, item, disposer) {
    disposers[j] = disposer;
    if (indexes) {
      const [s, set] = createSignal(j);
      indexes[j] = set;
      return mapFn(item, s);
    }
    return mapFn(item);
  }
}

// --- Flow Components: Show & For ---
export function Show(props) {
  const condition = createMemo(() => props.when);
  return createMemo(() => {
    const c = condition();
    if (c) {
      const ch = props.children;
      return typeof ch === 'function' ? ch(c) : ch;
    }
    return props.fallback ?? null;
  });
}

export function For(props) {
  const fallback = 'fallback' in props ? { fallback: () => props.fallback } : undefined;
  return createMemo(mapArray(() => props.each, props.children, fallback));
}

// --- Template Cloning & Node Traversal Primitives ---
export function template(html) {
  let cachedNode = null;
  return () => {
    if (!cachedNode && BROWSER) {
      const t = document.createElement('template');
      t.innerHTML = html;
      cachedNode = t.content.firstElementChild || t.content.firstChild;
    }
    return cachedNode ? cachedNode.cloneNode(true) : null;
  };
}

export function child(node, index = 0) {
  let curr = node ? node.firstChild : null;
  while (curr && index > 0) {
    curr = curr.nextSibling;
    index--;
  }
  return curr;
}

export function sibling(node, count = 1) {
  let curr = node;
  while (curr && count > 0) {
    curr = curr.nextSibling;
    count--;
  }
  return curr;
}

// --- High-Performance Fine-Grained DOM Bindings
export function resolveDomTarget(target) {
  if (!BROWSER || !target) return null;
  if (typeof target !== 'string') return target;
  return (
    document.getElementById(target) ||
    document.querySelector(`[data-erm-bind-id="${CSS?.escape ? CSS.escape(target) : target}"]`)
  );
}

export function bindText(target, accessor) {
  createRenderEffect(() => {
    const el = resolveDomTarget(target);
    if (!el) return;
    const val = accessor();
    const str = val === null || val === undefined ? '' : String(val);
    if (el.textContent !== str) {
      el.textContent = str;
    }
  });
}

export function bindEvent(target, eventName, handler) {
  const el = resolveDomTarget(target);
  if (!el) return;
  const listener = (event) => {
    batch(() => {
      handler(event);
    });
  };
  el.addEventListener(eventName, listener);
  onCleanup(() => {
    el.removeEventListener(eventName, listener);
  });
}

export function bindAttr(target, attrName, accessor) {
  createRenderEffect(() => {
    const el = resolveDomTarget(target);
    if (!el) return;
    const val = accessor();
    if (attrName === 'value') {
      if (el.value !== (val ?? '')) el.value = val ?? '';
    } else if (attrName === 'checked') {
      el.checked = Boolean(val);
    } else if (attrName.startsWith('aria-') && typeof val === 'boolean') {
      el.setAttribute(attrName, val ? 'true' : 'false');
    } else if (val === false || val === null || val === undefined) {
      el.removeAttribute(attrName);
    } else {
      el.setAttribute(attrName, val === true ? '' : String(val));
    }
  });
}

export function bindSpread(target, accessor, baseClass = '') {
  const prevListeners = new Map();
  let prevKeys = new Set();

  const clearListeners = (el) => {
    for (const [evName, fn] of prevListeners.entries()) {
      el.removeEventListener(evName, fn);
    }
    prevListeners.clear();
  };

  onCleanup(() => {
    const el = resolveDomTarget(target);
    if (el) clearListeners(el);
  });

  createRenderEffect(() => {
    const el = resolveDomTarget(target);
    if (!el) return;

    clearListeners(el);
    const raw = typeof accessor === 'function' ? accessor() : accessor;
    const next = {};
    if (raw && typeof raw === 'object') {
      for (const k of Object.keys(raw)) {
        next[k] = raw[k];
      }
    }

    for (const oldKey of prevKeys) {
      if (!(oldKey in next) || next[oldKey] === false || next[oldKey] === null || next[oldKey] === undefined) {
        if (oldKey === 'class') {
          if (baseClass) el.setAttribute('class', baseClass);
          else el.removeAttribute('class');
        } else if (oldKey !== 'id' && oldKey !== 'children') {
          el.removeAttribute(oldKey);
        }
      }
    }

    const nextKeys = new Set();
    if (baseClass && !('class' in next)) {
      el.setAttribute('class', baseClass);
    }

    for (const k of Object.keys(next)) {
      if (k === 'children' || k === 'slot' || k.startsWith('__erm')) continue;
      const val = next[k];

      if (k.startsWith('on:') || /^on[A-Z]/.test(k) || (k.startsWith('on') && k.length > 2 && typeof val === 'function')) {
        if (typeof val === 'function') {
          const evName = k.startsWith('on:') ? k.slice(3).toLowerCase() : k.slice(2).toLowerCase();
          const listener = (e) => val(e);
          el.addEventListener(evName, listener);
          prevListeners.set(evName, listener);
        }
        continue;
      }

      nextKeys.add(k);
      if (k === 'class') {
        const merged = [baseClass, val].filter((v) => v !== undefined && v !== null && v !== false && v !== '').join(' ').trim();
        if (merged) el.setAttribute('class', merged);
        else el.removeAttribute('class');
      } else if (k === 'value') {
        if (el.value !== (val ?? '')) el.value = val ?? '';
      } else if (k === 'checked') {
        el.checked = Boolean(val);
      } else if (k.startsWith('aria-') && typeof val === 'boolean') {
        el.setAttribute(k, val ? 'true' : 'false');
      } else if (val === false || val === null || val === undefined) {
        el.removeAttribute(k);
      } else {
        el.setAttribute(k, val === true ? '' : String(val));
      }
    }

    prevKeys = nextKeys;
  });
}

// --- Owner-Tree Context ---
export function setContext(key, value) {
  if (Owner) {
    Owner.context = Object.assign(Object.create(Owner.context || null), { [key]: value });
  }
}

export function getContext(key) {
  return Owner?.context ? Owner.context[key] : undefined;
}

export function bindProvider(target, contextVar, accessor) {
  const key = contextVar && (contextVar.id || contextVar);
  setContext(key, accessor);
  createRenderEffect(() => {
    const el = typeof target === 'string' && typeof document !== 'undefined' ? document.getElementById(target) : target;
    if (el) {
      if (!el.__erm_providers) el.__erm_providers = {};
      el.__erm_providers[key] = accessor();
    }
  });
}

export function renderIf(anchorId, branchesFn) {
  createRenderEffect(() => {
    const anchor = document.getElementById(anchorId);
    if (!anchor) return;
    let newHtml = '';
    try {
      newHtml = branchesFn();
    } catch (e) {
      console.error("[renderIf error]", e);
    }
    const currentInner = anchor.innerHTML;
    if (anchor.__erm_last_html !== newHtml || currentInner.trim() !== newHtml.trim()) {
      anchor.__erm_last_html = newHtml;
      // Reconcile or update innerHTML
      const temp = document.createElement('div');
      temp.innerHTML = newHtml;
      reconcileNodes(anchor, Array.from(temp.childNodes));
    }
  });
}

export function renderFor(anchorId, getCollection, renderItem, renderEmpty) {
  createRenderEffect(() => {
    const anchor = document.getElementById(anchorId);
    if (!anchor) return;
    let items = [];
    try {
      items = getCollection();
    } catch (e) { }
    if (!Array.isArray(items)) items = [];
    const itemsJson = JSON.stringify(items);
    if (anchor.__erm_last_items !== itemsJson || anchor.__erm_rendered !== true) {
      anchor.__erm_last_items = itemsJson;
      anchor.__erm_rendered = true;
      const temp = document.createElement('div');
      if (items.length === 0 && typeof renderEmpty === 'function') {
        temp.innerHTML = renderEmpty();
      } else {
        let html = '';
        items.forEach((item, index) => {
          try {
            html += renderItem(item, index);
          } catch (e) {
            console.error("[renderFor item error]", e);
          }
        });
        temp.innerHTML = html;
      }
      reconcileNodes(anchor, Array.from(temp.childNodes));
    }
  });
}

export function useStyle(styleObj) {
  return styleObj;
}

// --- Comment-Anchored Fine-Grained Blocks ---
export function ifBlock(anchor, conditionFn, renderTrue, renderFalse) {
  const marker = typeof anchor === 'string' && BROWSER ? document.getElementById(anchor) : anchor;
  if (!marker || !marker.parentNode) return;

  let currentDispose = null;
  let currentNodes = [];
  let currentBranch = null;

  createRenderEffect(() => {
    const cond = Boolean(conditionFn());
    if (cond === currentBranch) return;
    currentBranch = cond;

    if (currentDispose) {
      currentDispose();
      currentDispose = null;
    }
    currentNodes.forEach(n => {
      if (n.parentNode) n.parentNode.removeChild(n);
    });
    currentNodes = [];

    const render = cond ? renderTrue : renderFalse;
    if (typeof render === 'function') {
      createRoot((dispose) => {
        currentDispose = dispose;
        const rendered = render();
        if (rendered) {
          const list = Array.isArray(rendered) ? rendered : [rendered];
          list.forEach(n => {
            if (n instanceof Node) {
              marker.parentNode.insertBefore(n, marker);
              currentNodes.push(n);
            }
          });
        }
      });
    }
  });

  onCleanup(() => {
    if (currentDispose) currentDispose();
    currentNodes.forEach(n => {
      if (n.parentNode) n.parentNode.removeChild(n);
    });
  });
}

export function eachBlock(anchor, getItems, renderItem) {
  const marker = typeof anchor === 'string' && BROWSER ? document.getElementById(anchor) : anchor;
  if (!marker || !marker.parentNode) return;

  const parent = marker.parentNode;
  const mappedHelper = mapArray(
    () => {
      const items = getItems();
      return Array.isArray(items) ? items : [];
    },
    (item, index) => {
      const rendered = renderItem(item, index);
      return Array.isArray(rendered) ? rendered : [rendered];
    }
  );

  let prevNodes = [];

  createRenderEffect(() => {
    const nestedNodes = mappedHelper();
    const newNodes = [];
    nestedNodes.forEach(arr => {
      if (Array.isArray(arr)) {
        arr.forEach(n => { if (n instanceof Node) newNodes.push(n); });
      } else if (arr instanceof Node) {
        newNodes.push(arr);
      }
    });

    const newSet = new Set(newNodes);
    prevNodes.forEach(n => {
      if (!newSet.has(n) && n.parentNode) {
        n.parentNode.removeChild(n);
      }
    });

    newNodes.forEach(n => {
      parent.insertBefore(n, marker);
    });

    prevNodes = newNodes;
  });

  onCleanup(() => {
    prevNodes.forEach(n => {
      if (n.parentNode) n.parentNode.removeChild(n);
    });
  });
}

let nextDynamicEventId = 0;
const dynamicEvents = {};
export function registerEvent(event, handler) {
  const id = ++nextDynamicEventId;
  dynamicEvents[id] = { event, handler };
  return `data-erm-evt-id="${id}"`;
}

// DOM Reconciliation / Diffing Helper for HTML chunks
function reconcileNodes(parent, newNodes) {
  // Filter newNodes to exclude script tags and error overlays
  const cleanNewNodes = newNodes.filter(n => {
    if (n.nodeType === Node.ELEMENT_NODE) {
      const tag = n.tagName.toUpperCase();
      return tag !== 'SCRIPT' && tag !== 'ERM-ERROR-OVERLAY';
    }
    return true;
  });

  // Filter parent childNodes to match content nodes
  const childNodes = Array.from(parent.childNodes).filter(n => {
    if (n.nodeType === Node.ELEMENT_NODE) {
      const tag = n.tagName.toUpperCase();
      return tag !== 'SCRIPT' && tag !== 'ERM-ERROR-OVERLAY';
    }
    return true;
  });

  for (let k = cleanNewNodes.length; k < childNodes.length; k++) {
    if (childNodes[k] && childNodes[k].parentNode === parent) {
      parent.removeChild(childNodes[k]);
    }
  }

  for (let k = 0; k < cleanNewNodes.length; k++) {
    let existing = childNodes[k];
    let incoming = cleanNewNodes[k];
    if (!existing) {
      parent.appendChild(incoming);
    } else if (existing.nodeType !== incoming.nodeType) {
      parent.replaceChild(incoming, existing);
    } else if (existing.nodeType === Node.TEXT_NODE) {
      if (existing.nodeValue !== incoming.nodeValue) {
        existing.nodeValue = incoming.nodeValue;
      }
    } else if (existing.nodeType === Node.ELEMENT_NODE) {
      if (existing.tagName !== incoming.tagName) {
        parent.replaceChild(incoming, existing);
      } else {
        for (let attr of Array.from(existing.attributes)) {
          if (!incoming.hasAttribute(attr.name)) {
            existing.removeAttribute(attr.name);
          }
        }
        for (let attr of Array.from(incoming.attributes)) {
          if (existing.getAttribute(attr.name) !== attr.value) {
            existing.setAttribute(attr.name, attr.value);
          }
        }
        if (existing.tagName === 'INPUT' || existing.tagName === 'TEXTAREA') {
          let incomingVal = incoming.value;
          if (existing.tagName === 'TEXTAREA' && incoming.hasAttribute('value')) {
            incomingVal = incoming.getAttribute('value');
          }
          if (document.activeElement !== existing && existing.value !== incomingVal) {
            existing.value = incomingVal;
          }
          if (existing.checked !== incoming.checked) {
            existing.checked = incoming.checked;
          }
        }
        reconcileNodes(existing, Array.from(incoming.childNodes));
      }
    }
  }

  // Bind dynamic event attributes inside reconciled nodes
  parent.querySelectorAll('[data-erm-evt-id]').forEach(el => {
    const id = el.getAttribute('data-erm-evt-id');
    if (el.__erm_evt_id !== id) {
      if (el.__erm_evt_listener && el.__erm_evt_type) {
        el.removeEventListener(el.__erm_evt_type, el.__erm_evt_listener);
      }
      const ev = dynamicEvents[id];
      if (ev) {
        const wrapper = (event) => batch(() => ev.handler(event));
        el.addEventListener(ev.event, wrapper);
        el.__erm_evt_id = id;
        el.__erm_evt_type = ev.event;
        el.__erm_evt_listener = wrapper;
      }
    }
  });
}

// --- Eronom Reactive State Primitives ---
const statesRegistry = new Map();

function createArrayProxy(arr, setter, name) {
  return new Proxy(arr, {
    get(target, prop) {
      const res = target[prop];
      if (typeof res === 'function') {
        const mutators = ['push', 'pop', 'shift', 'unshift', 'splice', 'sort', 'reverse'];
        if (mutators.includes(prop)) {
          return (...args) => {
            const ret = target[prop].apply(target, args);
            if (name) {
              setHmrState(name, target);
            }
            setter([...target]);
            return ret;
          };
        }
        return res.bind(target);
      }
      return res;
    },
    set(target, prop, newVal) {
      target[prop] = newVal;
      setter([...target]);
      if (name) {
        setHmrState(name, target);
      }
      return true;
    }
  });
}

function createObjectProxy(obj, setter, name) {
  return new Proxy(obj, {
    get(target, prop, receiver) {
      return Reflect.get(target, prop, receiver);
    },
    set(target, prop, newVal, receiver) {
      target[prop] = newVal;
      if (name) {
        setHmrState(name, target);
      }
      setter({ ...target });
      return true;
    }
  });
}

export const erm = {
  init(val, name) {
    if (name && statesRegistry.has(name)) {
      return statesRegistry.get(name);
    }
    if (val && typeof val === 'object' && ('_get' in val || (val.target && '_get' in val.target))) {
      if (name) statesRegistry.set(name, val);
      return val;
    }
    const hmrVal = name ? getHmrState(name) : undefined;
    if (hmrVal !== undefined) {
      val = hmrVal;
    }

    if (typeof val === 'function') {
      const memo = createMemo(val, undefined, { name });
      const signal = {
        _get: memo,
        _name: name,
        _isDerived: true
      };
      Object.defineProperty(signal, 'value', {
        get() { return memo(); },
        enumerable: true,
        configurable: true
      });
      signal.toString = () => String(memo());
      signal.valueOf = () => memo();
      signal[Symbol.toPrimitive] = () => memo();
      if (name) statesRegistry.set(name, signal);
      return signal;
    }

    const [get, set] = createSignal(val, { name });
    const signal = {
      _get: get,
      _set: set,
      _name: name
    };

    Object.defineProperty(signal, 'value', {
      get() {
        return erm.get(signal);
      },
      set(newVal) {
        return erm.set(signal, newVal);
      },
      enumerable: true,
      configurable: true
    });

    signal.toString = () => String(get());
    signal.valueOf = () => get();
    signal[Symbol.toPrimitive] = () => get();

    const result = new Proxy(signal, {
      get(target, prop, receiver) {
        if (prop in target || typeof prop === 'symbol') {
          return Reflect.get(target, prop, receiver);
        }
        const current = target.value;
        if (current && typeof current === 'object' && prop in current) {
          return current[prop];
        }
        return undefined;
      },
      set(target, prop, newVal, receiver) {
        if (prop in target || prop === 'value') {
          return Reflect.set(target, prop, newVal, receiver);
        }
        const current = target.value;
        if (current && typeof current === 'object') {
          target.value = { ...current, [prop]: newVal };
          return true;
        }
        return Reflect.set(target, prop, newVal, receiver);
      }
    });

    if (name) {
      statesRegistry.set(name, result);
    }

    return result;
  },

  get(signal) {
    if (signal === null || signal === undefined) return signal;
    if (typeof signal._get === 'function') {
      const current = signal._get();
      if (Array.isArray(current) && typeof signal._set === 'function') {
        return createArrayProxy(current, signal._set, signal._name);
      }
      if (current && typeof current === 'object' && typeof signal._set === 'function') {
        return createObjectProxy(current, signal._set, signal._name);
      }
      return current;
    }
    if (typeof signal === 'function') {
      return signal();
    }
    if (typeof signal === 'object' && 'value' in signal) {
      return signal.value;
    }
    return signal;
  },

  set(signal, newVal) {
    if (signal === null || signal === undefined) return newVal;
    if (typeof signal._set === 'function') {
      if (signal._name) {
        setHmrState(signal._name, newVal);
      }
      signal._set(newVal);
      return newVal;
    }
    if (typeof signal === 'function') {
      return signal(newVal);
    }
    if (typeof signal === 'object' && 'value' in signal) {
      signal.value = newVal;
      return newVal;
    }
    return newVal;
  },

  update(signal, d = 1) {
    var value = erm.get(signal);
    var result = d === 1 ? value++ : value--;
    erm.set(signal, value);
    return result;
  },

  update_pre(signal, d = 1) {
    var value = erm.get(signal);
    return erm.set(signal, d === 1 ? ++value : --value);
  },

  mutate(signal, value) {
    erm.set(signal, untrack(() => erm.get(signal)));
    return value;
  },

  notify(signal) {
    return erm.set(signal, untrack(() => erm.get(signal)));
  },

  inc(signal, step = 1) {
    const current = Number(erm.get(signal)) || 0;
    return erm.set(signal, current + step);
  },

  dec(signal, step = 1) {
    return erm.inc(signal, -step);
  },

  useProps(rawProps) {
    return useProps(rawProps);
  },

  unwrap(v) {
    return unwrap(v);
  }
};

export function unwrap(v) {
  if (v && typeof v === 'object' && '_get' in v) {
    return v._get();
  }
  if (v && typeof v === 'object' && 'value' in v) {
    return v.value;
  }
  return v;
}

export function useProps(rawProps) {
  const p = rawProps || {};
  if (p.__isPropsProxy) return p;
  return new Proxy(p, {
    get(target, prop) {
      if (prop === '__isPropsProxy') return true;
      if (!(prop in target)) return undefined;
      let val = target[prop];
      if (typeof val === 'function') {
        val = val();
      }
      return val;
    },
    has(target, prop) {
      return prop in target;
    },
    ownKeys(target) {
      return Reflect.ownKeys(target);
    },
    getOwnPropertyDescriptor(target, prop) {
      return {
        enumerable: true,
        configurable: true,
        value: this.get(target, prop),
      };
    }
  });
}

export function useState(val, name) {
  return erm.init(val, name);
}

export function useEffect(callback, depsFn) {
  let lastDeps;
  let hasRun = false;
  let cleanup;

  createEffect(() => {
    if (typeof cleanup === 'function') {
      try { cleanup(); } catch (e) { console.error("Effect cleanup failed:", e); }
      cleanup = null;
    }

    let shouldRun = false;
    let currentDeps;

    if (depsFn) {
      try {
        currentDeps = typeof depsFn === 'function' ? depsFn() : depsFn;
      } catch (e) {
        console.error("Effect deps evaluation failed:", e);
      }
    }

    if (!hasRun) {
      shouldRun = true;
      hasRun = true;
    } else if (depsFn && currentDeps && lastDeps) {
      shouldRun = currentDeps.some((dep, idx) => dep !== lastDeps[idx]);
    } else if (!depsFn) {
      shouldRun = true;
    }

    lastDeps = currentDeps;

    if (shouldRun) {
      if (depsFn) {
        untrack(() => {
          cleanup = callback();
        });
      } else {
        cleanup = callback();
      }
    }
  });

  onCleanup(() => {
    if (typeof cleanup === 'function') {
      try { cleanup(); } catch (e) { console.error("Effect cleanup failed:", e); }
      cleanup = null;
    }
  });
}

export const effect = createEffect;

const [paramsSignal, setParamsSignal] = createSignal({});
export function setParams(p) { setParamsSignal(p || {}); }
export function useParams() {
  return paramsSignal();
}

// --- Reactive Resources & Loading Boundaries ---
let pendingResources = 0;
const [hasPendingResources, setHasPendingResources] = createSignal(false);

export function trackPromise(promise) {
  if (!promise || typeof promise.finally !== 'function') return promise;
  pendingResources++;
  setHasPendingResources(true);
  promise.finally(() => {
    pendingResources--;
    if (pendingResources <= 0) {
      pendingResources = 0;
      setHasPendingResources(false);
      dismissLoadingFallback();
    }
  });
  return promise;
}

export function dismissLoadingFallback() {
  if (!BROWSER) return;
  const fallback = document.getElementById('erm-loading-fallback');
  const content = document.getElementById('erm-loading-content');
  if (fallback && content) {
    fallback.style.display = 'none';
    content.style.display = 'contents';
  }
  document.querySelectorAll('.erm-suspense-container').forEach(s => {
    const fb = s.querySelector('.erm-suspense-fallback');
    const ct = s.querySelector('.erm-suspense-content');
    if (fb && ct) {
      fb.style.display = 'none';
      ct.style.display = 'contents';
    }
  });
}

if (BROWSER) {
  queueMicrotask(() => {
    if (pendingResources === 0) {
      dismissLoadingFallback();
    }
  });
}

export async function useFetch(url, options = {}) {
  const fetchOptions = (typeof options === 'object' && options !== null) ? options : {};
  const name = typeof options === 'string' ? options : (options && options.name);
  const p = (async () => {
    try {
      const res = await fetch(url, fetchOptions);
      if (!res.ok) {
        console.warn(`useFetch: HTTP ${res.status} for ${url}`);
        return erm.init(null, name);
      }
      const contentType = res.headers && typeof res.headers.get === 'function' ? res.headers.get('content-type') : '';
      const data = contentType && contentType.includes('application/json')
        ? await res.json()
        : await res.json().catch(() => res.text());
      return erm.init(data, name);
    } catch (err) {
      console.error(`useFetch error for ${url}:`, err);
      return erm.init(null, name);
    }
  })();
  trackPromise(p);
  return p;
}

export function createResource(source, fetcher) {
  if (arguments.length === 1) {
    fetcher = source;
    source = true;
  }
  const [data, setData] = createSignal(undefined);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal(undefined);

  let activePromise = null;

  async function load() {
    setLoading(true);
    setError(undefined);
    try {
      const src = typeof source === 'function' ? source() : source;
      if (!src) {
        setLoading(false);
        return;
      }
      const p = fetcher(src);
      activePromise = p;
      trackPromise(p);
      const res = await p;
      if (activePromise === p) {
        setData(res);
        setLoading(false);
      }
    } catch (err) {
      setError(err);
      setLoading(false);
    }
  }

  if (typeof source === 'function') {
    createEffect(load);
  } else {
    load();
  }

  return [data, {
    loading,
    error,
    refetch: load,
    mutate: (v) => setData(v)
  }];
}

// --- Client-Side Router / Navigation Interceptor ---
let currentPageRootDispose = null;
export function setCurrentPageDispose(dispose) {
  currentPageRootDispose = dispose;
}

// --- Component-Level HMR Proxy ---
export function createHmrProxy(initialComponent, modulePath) {
  const [componentSignal, setComponentSignal] = createSignal(() => initialComponent);

  if (hot) {
    hot.accept((newMod) => {
      const updated = newMod && (newMod.default || newMod);
      if (typeof updated === 'function') {
        setComponentSignal(() => updated);
      }
    });
  }

  return function HmrProxyComponent(props) {
    return createMemo(() => {
      const Comp = componentSignal();
      return Comp ? Comp(props) : null;
    });
  };
}

async function navigate(path, push = true) {
  try {
    clearHmrState();
    const res = await fetch(path, {
      headers: { 'Accept': 'application/json, text/html' }
    });
    const contentType = res.headers.get('content-type') || '';
    if (contentType.includes('application/json')) {
      const data = await res.json();
      if (typeof setParams === 'function') {
        setParams(data.params || data);
      }
      if (data.title) document.title = data.title;
      if (push) history.pushState(null, '', path);
      return;
    }

    const html = await res.text();

    const parser = new DOMParser();
    const doc = parser.parseFromString(html, 'text/html');

    document.title = doc.title;

    // Dispose old page root to prevent memory leaks and clean up all subscriptions
    if (typeof currentPageRootDispose === 'function') {
      try { currentPageRootDispose(); } catch (e) { console.error("Page dispose failed:", e); }
      currentPageRootDispose = null;
    }
    statesRegistry.clear();

    // Update style blocks
    const newStyle = doc.getElementById('__erm_styles');
    const oldStyle = document.getElementById('__erm_styles');
    if (newStyle && oldStyle) {
      if (newStyle.tagName === 'LINK') {
        if (oldStyle.getAttribute('href') !== newStyle.getAttribute('href')) {
          oldStyle.setAttribute('href', newStyle.getAttribute('href') || '');
        }
      } else {
        oldStyle.innerHTML = newStyle.innerHTML;
      }
    } else if (newStyle) {
      document.head.appendChild(newStyle.cloneNode(true));
    } else if (oldStyle) {
      oldStyle.remove();
    }

    const newScopedStyle = doc.getElementById('__erm_scoped_styles');
    const oldScopedStyle = document.getElementById('__erm_scoped_styles');
    if (newScopedStyle && oldScopedStyle) {
      oldScopedStyle.innerHTML = newScopedStyle.innerHTML;
    } else if (newScopedStyle) {
      document.head.appendChild(newScopedStyle.cloneNode(true));
    } else if (oldScopedStyle) {
      oldScopedStyle.remove();
    }

    // Collect page scripts before reconciling body
    const scriptElements = Array.from(doc.querySelectorAll('script.__erm_script'));
    const scriptData = scriptElements.map(s => ({
      type: s.type,
      text: s.textContent || s.text || ''
    }));
    scriptElements.forEach(s => s.remove());

    reconcileNodes(document.body, Array.from(doc.body.childNodes));
    if (pendingResources === 0) dismissLoadingFallback();

    // Clean up previous dynamically injected page scripts
    document.querySelectorAll('head script.__erm_script').forEach(s => s.remove());

    // Reset cached directive state on reconciled anchors so new page scripts re-render cleanly
    document.querySelectorAll('[id^="erm-if-"], [id^="erm-for-"]').forEach(el => {
      delete el.__erm_last_html;
      delete el.__erm_last_items;
      delete el.__erm_rendered;
    });

    // Execute new page scripts
    for (const item of scriptData) {
      if (item.type === 'module') {
        const origin = location.origin;
        const moduleCode = item.text
          .replace(/\bfrom\s*(['"])(\/[^'"]+)\1/g, `from "${origin}$2"`)
          .replace(/\bimport\s*(['"])(\/[^'"]+)\1/g, `import "${origin}$2"`)
          .replace(/\bimport\s*\(\s*(['"])(\/[^'"]+)\1\s*\)/g, `import("${origin}$2")`);
        const blob = new Blob([moduleCode], { type: 'application/javascript' });
        const url = URL.createObjectURL(blob);
        try {
          await import(url);
        } catch (err) {
          console.error("[ERM navigation] Page module script failed:", err);
        } finally {
          URL.revokeObjectURL(url);
        }
      } else {
        const newScript = document.createElement('script');
        newScript.className = '__erm_script';
        if (item.type) newScript.type = item.type;
        newScript.textContent = item.text;
        document.head.appendChild(newScript);
      }
    }

    if (push) {
      history.pushState(null, '', path);
    }
  } catch (err) {
    console.error("Navigation failed:", err);
    location.href = path;
  }
}

// --- Client Router & Application Mount ---
export function createRouter({ target, navigate: navFn }) {
  let controller = null;

  function handleLinkClick(e) {
    // Let browser handle modified clicks (new window/tab) or auxiliary clicks
    if (e.defaultPrevented || e.button !== 0) return;
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;

    const link = e.target.closest('a');
    if (!link || !link.href) return;
    if (link.target || link.hasAttribute('download')) return;

    const url = new URL(link.href);
    if (url.origin !== location.origin) return;
    if (url.pathname.startsWith('/api/')) return;

    e.preventDefault();
    navFn(url.pathname + url.search + url.hash, true);
  }

  function handlePopState() {
    navFn(location.pathname + location.search + location.hash, false);
  }

  return {
    start() {
      if (controller) return; // Idempotent: safe against double registration
      controller = new AbortController();
      const { signal } = controller;

      const root = (typeof target === 'function' ? target() : target) || (BROWSER ? (document.body || document) : null);
      if (root) {
        root.addEventListener('click', handleLinkClick, { signal });
      }
      if (typeof window !== 'undefined') {
        window.addEventListener('popstate', handlePopState, { signal });
      }
    },
    stop() {
      controller?.abort();
      controller = null;
    }
  };
}

export function mount(Component, { target, props = {} } = {}) {
  return createRoot((dispose) => {
    const nodes = Component(props);
    const container = (typeof target === 'string' ? document.querySelector(target) : target) || (BROWSER ? document.body : null);
    if (container && nodes) {
      const list = Array.isArray(nodes) ? nodes : [nodes];
      list.forEach(n => {
        if (n instanceof Node) container.appendChild(n);
      });
      onCleanup(() => {
        list.forEach(n => {
          if (n instanceof Node && n.parentNode) n.parentNode.removeChild(n);
        });
      });
    }
    return dispose;
  });
}

export { navigate };

export const defaultRouter = BROWSER
  ? createRouter({ target: () => document.body || document, navigate })
  : null;

if (defaultRouter) {
  defaultRouter.start();
}

hot?.dispose(() => defaultRouter?.stop());

// --- In-Place ERM Hot Module Replacement (HMR) ---
export async function applyErmHmr(targetPath, timestamp) {
  try {
    const url = new URL(location.href);
    url.searchParams.set('__erm_hmr_t', String(timestamp || Date.now()));

    const res = await fetch(url.href, {
      headers: {
        'Accept': 'text/html',
        'X-ERM-HMR': '1'
      }
    });

    if (!res.ok) {
      const errText = await res.text();
      const doc = new DOMParser().parseFromString(errText, 'text/html');
      const errFile = doc.body?.getAttribute('data-compile-error-file') || targetPath;
      const errMsg = doc.body?.getAttribute('data-compile-error-message') || `Server error (${res.status})`;
      const errFrame = doc.body?.getAttribute('data-compile-error-frame') || '';
      const errLine = doc.body?.getAttribute('data-compile-error-line');
      const errCol = doc.body?.getAttribute('data-compile-error-col');
      const displayFile = errLine ? `${errFile} (${errLine}:${errCol || 1})` : errFile;
      showError({
        type: 'Build Error',
        file: displayFile,
        message: errMsg,
        frame: errFrame,
        id: errFile
      });
      return;
    }

    if (typeof clearError === 'function') {
      clearError();
    }

    const html = await res.text();
    const doc = new DOMParser().parseFromString(html, 'text/html');

    // 1. Update Title
    if (doc.title && document.title !== doc.title) {
      document.title = doc.title;
    }

    // 2. Update Style blocks in-place
    const newScopedStyle = doc.getElementById('__erm_scoped_styles');
    const oldScopedStyle = document.getElementById('__erm_scoped_styles');
    if (newScopedStyle && oldScopedStyle) {
      oldScopedStyle.textContent = newScopedStyle.textContent;
    } else if (newScopedStyle) {
      document.head.appendChild(newScopedStyle.cloneNode(true));
    } else if (oldScopedStyle) {
      oldScopedStyle.remove();
    }

    const newStyle = doc.getElementById('__erm_styles');
    const oldStyle = document.getElementById('__erm_styles');
    if (newStyle && oldStyle) {
      if (newStyle.tagName === 'LINK') {
        const newHref = newStyle.getAttribute('href');
        if (newHref && oldStyle.getAttribute('href') !== newHref) {
          oldStyle.setAttribute('href', newHref);
        }
      } else {
        oldStyle.textContent = newStyle.textContent;
      }
    } else if (newStyle) {
      document.head.appendChild(newStyle.cloneNode(true));
    } else if (oldStyle) {
      oldStyle.remove();
    }

    // 3. Dispose old page reactive root (unsubscribes listeners & cleanups)
    if (typeof currentPageRootDispose === 'function') {
      try {
        currentPageRootDispose();
      } catch (e) {
        console.error('[eronom] [hmr] Error disposing previous root:', e);
      }
      currentPageRootDispose = null;
    }

    // Notice: We intentionally do NOT clear statesRegistry!
    // Active signals and state are preserved across HMR!

    // 4. Collect incoming page scripts
    const scriptElements = Array.from(doc.querySelectorAll('script.__erm_script'));
    const scriptData = scriptElements.map(s => ({
      type: s.type,
      text: s.textContent || s.text || ''
    }));
    // Remove all scripts from doc so reconcileNodes only touches DOM content
    doc.querySelectorAll('script').forEach(s => s.remove());

    // Clean up previous dynamically injected page scripts in current head/body
    document.querySelectorAll('head script.__erm_script').forEach(s => s.remove());
    document.querySelectorAll('body script.__erm_script').forEach(s => s.remove());

    // 5. Reconcile DOM in-place without page reload
    reconcileNodes(document.body, Array.from(doc.body.childNodes));
    if (pendingResources === 0) dismissLoadingFallback();

    // Reset cached directive state on existing anchors so that incoming scripts
    // re-render immediately against preserved reactive signals rather than skipping.
    document.querySelectorAll('[id^="erm-if-"], [id^="erm-for-"]').forEach(el => {
      delete el.__erm_last_html;
      delete el.__erm_last_items;
      delete el.__erm_rendered;
    });

    // 6. Execute updated page scripts
    for (const item of scriptData) {
      if (item.type === 'module') {
        const origin = location.origin;
        const moduleCode = item.text
          .replace(/\bfrom\s*(['"])(\/[^'"]+)\1/g, `from "${origin}$2"`)
          .replace(/\bimport\s*(['"])(\/[^'"]+)\1/g, `import "${origin}$2"`)
          .replace(/\bimport\s*\(\s*(['"])(\/[^'"]+)\1\s*\)/g, `import("${origin}$2")`);
        const blob = new Blob([moduleCode], { type: 'application/javascript' });
        const url = URL.createObjectURL(blob);
        try {
          await import(url);
        } catch (err) {
          console.error("[eronom] [hmr] Page module script failed:", err);
          showError({
            type: 'Runtime Error',
            file: targetPath,
            message: err.message,
            stack: err.stack
          });
        } finally {
          URL.revokeObjectURL(url);
        }
      } else {
        const newScript = document.createElement('script');
        newScript.className = '__erm_script';
        if (item.type) newScript.type = item.type;
        newScript.textContent = item.text;
        document.head.appendChild(newScript);
      }
    }

    console.log(`[eronom] [hmr] ${targetPath}`);
  } catch (err) {
    console.error('[eronom] [hmr] Update error:', err);
    location.reload();
  }
}



