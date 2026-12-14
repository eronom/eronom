// Eronom Browser IndexedDB Client & Reactive Persistence Module
// Modular ES runtime for structured object stores, secondary indexes, cursors, and transactions

import {
  BROWSER,
  createSignal,
  createEffect,
  createMemo,
  onCleanup,
  batch,
  untrack,
  trackPromise,
  erm,
} from './runtime.js';

const MEM_DATABASES = new Map();
const STORE_LISTENERS = new Map();
const TAB_CHANNELS = new Map();
const TAB_CLIENT_ID = 'erm-tab-' + Math.random().toString(36).slice(2) + '-' + Date.now().toString(36);
let HOOK_SEQ = 0;

function storeChannelKey(dbName, storeName) {
  return dbName + '\0' + storeName;
}

function subscribeStore(dbName, storeName, listener) {
  const key = storeChannelKey(dbName, storeName);
  let set = STORE_LISTENERS.get(key);
  if (!set) {
    set = new Set();
    STORE_LISTENERS.set(key, set);
  }
  set.add(listener);
  return () => {
    const current = STORE_LISTENERS.get(key);
    if (current) {
      current.delete(listener);
      if (current.size === 0) STORE_LISTENERS.delete(key);
    }
  };
}

function dispatchLocalStoreListeners(dbName, storeNames, key, sourceOrigin, remote) {
  const list = Array.isArray(storeNames) ? storeNames : [storeNames];
  for (let i = 0; i < list.length; i++) {
    const storeName = list[i];
    const listeners = STORE_LISTENERS.get(storeChannelKey(dbName, storeName));
    if (!listeners || listeners.size === 0) continue;
    const evt = { dbName, storeName, key, sourceOrigin, remote: Boolean(remote) };
    listeners.forEach((fn) => {
      try {
        fn(evt);
      } catch (err) {
        console.error('[ERM IndexedDB] Store listener error:', err);
      }
    });
  }
}

function attachTabChannel(dbName) {
  if (!BROWSER || typeof BroadcastChannel === 'undefined') {
    return () => {};
  }
  let entry = TAB_CHANNELS.get(dbName);
  if (!entry) {
    const ch = new BroadcastChannel('eronom:idb:' + dbName);
    entry = { channel: ch, refs: 0 };
    ch.onmessage = (event) => {
      const msg = event && event.data;
      if (!msg || msg.senderId === TAB_CLIENT_ID || msg.dbName !== dbName) return;
      dispatchLocalStoreListeners(dbName, msg.storeNames || [], msg.key, msg.senderId, true);
    };
    TAB_CHANNELS.set(dbName, entry);
  }
  entry.refs += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const current = TAB_CHANNELS.get(dbName);
    if (!current) return;
    current.refs -= 1;
    if (current.refs <= 0) {
      try {
        current.channel.close();
      } catch (_err) {
        // Ignore channel close errors
      }
      TAB_CHANNELS.delete(dbName);
    }
  };
}

function emitStoreChange(dbName, storeNames, key, sourceOrigin, syncTabs) {
  const list = Array.isArray(storeNames) ? storeNames : [storeNames];
  dispatchLocalStoreListeners(dbName, list, key, sourceOrigin, false);
  if (syncTabs && BROWSER && typeof BroadcastChannel !== 'undefined') {
    const existing = TAB_CHANNELS.get(dbName);
    if (existing) {
      try {
        existing.channel.postMessage({
          dbName,
          storeNames: list,
          key,
          senderId: TAB_CLIENT_ID,
          ts: Date.now(),
        });
      } catch (_err) {
        // Ignore non-cloneable key payloads
      }
    } else {
      try {
        const tempCh = new BroadcastChannel('eronom:idb:' + dbName);
        tempCh.postMessage({
          dbName,
          storeNames: list,
          key,
          senderId: TAB_CLIENT_ID,
          ts: Date.now(),
        });
        tempCh.close();
      } catch (_err) {
        // Ignore broadcast failure
      }
    }
  }
}

function hasNativeIndexedDB() {
  if (!BROWSER) return false;
  try {
    return typeof indexedDB !== 'undefined' && indexedDB !== null;
  } catch (_err) {
    return false;
  }
}

/**
 * Returns true if browser IndexedDB is available in the current execution context.
 */
export function isIndexedDBSupported() {
  return hasNativeIndexedDB();
}

function makeRangeFallback(lower, upper, lowerOpen, upperOpen) {
  return {
    __ermKeyRange: true,
    lower,
    upper,
    lowerOpen: Boolean(lowerOpen),
    upperOpen: Boolean(upperOpen),
    includes(key) {
      if (lower !== undefined) {
        const cmpL = compareIdbKeys(key, lower);
        if (lowerOpen ? cmpL <= 0 : cmpL < 0) return false;
      }
      if (upper !== undefined) {
        const cmpU = compareIdbKeys(key, upper);
        if (upperOpen ? cmpU >= 0 : cmpU > 0) return false;
      }
      return true;
    },
  };
}

/**
 * SSR-safe wrapper around browser IDBKeyRange constructors.
 */
export const keyRange = {
  only(value) {
    if (BROWSER && typeof IDBKeyRange !== 'undefined') {
      return IDBKeyRange.only(value);
    }
    return makeRangeFallback(value, value, false, false);
  },
  lowerBound(lower, open = false) {
    if (BROWSER && typeof IDBKeyRange !== 'undefined') {
      return IDBKeyRange.lowerBound(lower, Boolean(open));
    }
    return makeRangeFallback(lower, undefined, Boolean(open), false);
  },
  upperBound(upper, open = false) {
    if (BROWSER && typeof IDBKeyRange !== 'undefined') {
      return IDBKeyRange.upperBound(upper, Boolean(open));
    }
    return makeRangeFallback(undefined, upper, false, Boolean(open));
  },
  bound(lower, upper, lowerOpen = false, upperOpen = false) {
    if (BROWSER && typeof IDBKeyRange !== 'undefined') {
      return IDBKeyRange.bound(lower, upper, Boolean(lowerOpen), Boolean(upperOpen));
    }
    return makeRangeFallback(lower, upper, Boolean(lowerOpen), Boolean(upperOpen));
  },
};

function createDomError(name, message) {
  const err = new Error(message || name);
  err.name = name;
  return err;
}

function keyTypeRank(k) {
  if (typeof k === 'number') return 0;
  if (k instanceof Date) return 1;
  if (typeof k === 'string') return 2;
  if (k instanceof ArrayBuffer || ArrayBuffer.isView(k)) return 3;
  if (Array.isArray(k)) return 4;
  return 5;
}

function compareIdbKeys(a, b) {
  if (a === b) return 0;
  const rankA = keyTypeRank(a);
  const rankB = keyTypeRank(b);
  if (rankA !== rankB) return rankA < rankB ? -1 : 1;

  if (rankA === 0) {
    if (Number.isNaN(a) && Number.isNaN(b)) return 0;
    return a < b ? -1 : 1;
  }
  if (rankA === 1) {
    const ta = a.getTime();
    const tb = b.getTime();
    return ta === tb ? 0 : ta < tb ? -1 : 1;
  }
  if (rankA === 2) {
    return a < b ? -1 : 1;
  }
  if (rankA === 3) {
    const ba = a instanceof ArrayBuffer ? new Uint8Array(a) : new Uint8Array(a.buffer, a.byteOffset, a.byteLength);
    const bb = b instanceof ArrayBuffer ? new Uint8Array(b) : new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
    const minLen = Math.min(ba.length, bb.length);
    for (let i = 0; i < minLen; i++) {
      if (ba[i] !== bb[i]) return ba[i] < bb[i] ? -1 : 1;
    }
    return ba.length === bb.length ? 0 : ba.length < bb.length ? -1 : 1;
  }
  if (rankA === 4) {
    const minLen = Math.min(a.length, b.length);
    for (let i = 0; i < minLen; i++) {
      const cmp = compareIdbKeys(a[i], b[i]);
      if (cmp !== 0) return cmp;
    }
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  }
  const sa = String(a);
  const sb = String(b);
  return sa === sb ? 0 : sa < sb ? -1 : 1;
}

function extractKeyPathValue(record, keyPath) {
  if (keyPath == null || record == null || typeof record !== 'object') return undefined;
  if (Array.isArray(keyPath)) {
    const out = [];
    for (let i = 0; i < keyPath.length; i++) {
      const part = extractKeyPathValue(record, keyPath[i]);
      if (part === undefined) return undefined;
      out.push(part);
    }
    return out;
  }
  const parts = String(keyPath).split('.');
  let cur = record;
  for (let i = 0; i < parts.length; i++) {
    if (cur == null || typeof cur !== 'object') return undefined;
    cur = cur[parts[i]];
  }
  return cur;
}

function assignKeyPathValue(record, keyPath, value) {
  if (keyPath == null || Array.isArray(keyPath) || record == null || typeof record !== 'object') return;
  const parts = String(keyPath).split('.');
  let cur = record;
  for (let i = 0; i < parts.length - 1; i++) {
    const seg = parts[i];
    if (cur[seg] == null || typeof cur[seg] !== 'object') cur[seg] = {};
    cur = cur[seg];
  }
  cur[parts[parts.length - 1]] = value;
}

function cloneStructured(val) {
  if (val === undefined || val === null || typeof val !== 'object') return val;
  if (typeof structuredClone === 'function') {
    try {
      return structuredClone(val);
    } catch (_err) {
      // Fallback for proxies or non-cloneable wrappers
    }
  }
  if (val instanceof Date) return new Date(val.getTime());
  if (Array.isArray(val)) return val.map((item) => cloneStructured(item));
  const out = {};
  const keys = Object.keys(val);
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    out[k] = cloneStructured(val[k]);
  }
  return out;
}

function matchesQuery(key, query) {
  if (query === undefined || query === null) return true;
  if (typeof query === 'object' && typeof query.includes === 'function') {
    return query.includes(key);
  }
  if (typeof query === 'object' && ('lower' in query || 'upper' in query)) {
    if (query.lower !== undefined) {
      const cmpL = compareIdbKeys(key, query.lower);
      if (query.lowerOpen ? cmpL <= 0 : cmpL < 0) return false;
    }
    if (query.upper !== undefined) {
      const cmpU = compareIdbKeys(key, query.upper);
      if (query.upperOpen ? cmpU >= 0 : cmpU > 0) return false;
    }
    return true;
  }
  return compareIdbKeys(key, query) === 0;
}

function requestToPromise(req) {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error || createDomError('UnknownError', 'IndexedDB request failed'));
  });
}

function transactionToPromise(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error || createDomError('AbortError', 'IndexedDB transaction aborted'));
    tx.onerror = () => reject(tx.error || createDomError('UnknownError', 'IndexedDB transaction error'));
  });
}

function wrapNativeIndex(rawIndex) {
  return {
    raw: rawIndex,
    name: rawIndex.name,
    keyPath: rawIndex.keyPath,
    unique: rawIndex.unique,
    multiEntry: rawIndex.multiEntry,
    get(query) {
      return requestToPromise(rawIndex.get(query));
    },
    getKey(query) {
      return requestToPromise(rawIndex.getKey(query));
    },
    getAll(query, count) {
      return requestToPromise(count !== undefined ? rawIndex.getAll(query, count) : rawIndex.getAll(query));
    },
    getAllKeys(query, count) {
      return requestToPromise(count !== undefined ? rawIndex.getAllKeys(query, count) : rawIndex.getAllKeys(query));
    },
    count(query) {
      return requestToPromise(rawIndex.count(query));
    },
    iterate(options = {}) {
      return iterateNativeSource(rawIndex, options);
    },
  };
}

function iterateNativeSource(source, options = {}) {
  const {
    range = undefined,
    direction = 'next',
    offset = 0,
    limit = Infinity,
    keysOnly = false,
    onItem = null,
  } = options;

  return new Promise((resolve, reject) => {
    const results = [];
    let skipped = false;
    let yielded = 0;
    let stopped = false;

    const req = keysOnly
      ? source.openKeyCursor(range, direction)
      : source.openCursor(range, direction);

    req.onsuccess = (event) => {
      const cursor = event.target.result;
      if (!cursor || stopped || yielded >= limit) {
        resolve(results);
        return;
      }

      if (offset > 0 && !skipped) {
        skipped = true;
        cursor.advance(offset);
        return;
      }

      const value = keysOnly ? undefined : cursor.value;
      const key = cursor.key;
      const primaryKey = cursor.primaryKey;
      yielded += 1;

      if (typeof onItem === 'function') {
        const ctrl = {
          key,
          primaryKey,
          value,
          stop() {
            stopped = true;
          },
        };
        try {
          const decision = onItem(keysOnly ? key : value, key, ctrl);
          if (decision === false) stopped = true;
        } catch (err) {
          reject(err);
          return;
        }
      } else {
        results.push(keysOnly ? key : value);
      }

      if (stopped || yielded >= limit) {
        resolve(results);
        return;
      }
      cursor.continue();
    };

    req.onerror = () => {
      reject(req.error || createDomError('UnknownError', 'IndexedDB cursor error'));
    };
  });
}

function wrapNativeStore(rawStore) {
  return {
    raw: rawStore,
    name: rawStore.name,
    keyPath: rawStore.keyPath,
    autoIncrement: rawStore.autoIncrement,
    get indexNames() {
      return Array.from(rawStore.indexNames);
    },
    ensureIndex(indexName, keyPath, options = {}) {
      if (!rawStore.indexNames.contains(indexName)) {
        return wrapNativeIndex(rawStore.createIndex(indexName, keyPath, options));
      }
      return wrapNativeIndex(rawStore.index(indexName));
    },
    deleteIndex(indexName) {
      if (rawStore.indexNames.contains(indexName)) {
        rawStore.deleteIndex(indexName);
      }
    },
    index(indexName) {
      return wrapNativeIndex(rawStore.index(indexName));
    },
    get(key) {
      return requestToPromise(rawStore.get(key));
    },
    getKey(query) {
      return requestToPromise(rawStore.getKey(query));
    },
    getAll(query, count) {
      return requestToPromise(count !== undefined ? rawStore.getAll(query, count) : rawStore.getAll(query));
    },
    getAllKeys(query, count) {
      return requestToPromise(count !== undefined ? rawStore.getAllKeys(query, count) : rawStore.getAllKeys(query));
    },
    count(query) {
      return requestToPromise(rawStore.count(query));
    },
    put(value, key) {
      return requestToPromise(key !== undefined ? rawStore.put(value, key) : rawStore.put(value));
    },
    add(value, key) {
      return requestToPromise(key !== undefined ? rawStore.add(value, key) : rawStore.add(value));
    },
    delete(query) {
      return requestToPromise(rawStore.delete(query));
    },
    clear() {
      return requestToPromise(rawStore.clear());
    },
    iterate(options = {}) {
      return iterateNativeSource(rawStore, options);
    },
  };
}

function wrapNativeTransaction(rawTx, dbWrapper) {
  const donePromise = transactionToPromise(rawTx);
  return {
    raw: rawTx,
    db: dbWrapper,
    mode: rawTx.mode,
    get objectStoreNames() {
      return Array.from(rawTx.objectStoreNames);
    },
    done: donePromise,
    store(storeName) {
      return wrapNativeStore(rawTx.objectStore(storeName));
    },
    abort() {
      rawTx.abort();
    },
  };
}

function wrapNativeDatabase(rawDb, handlers = {}) {
  let closed = false;
  const origClose = rawDb.close.bind(rawDb);
  const syncTabs = Boolean(handlers && handlers.syncTabs);

  const wrapper = {
    raw: rawDb,
    name: rawDb.name,
    version: rawDb.version,
    get isClosed() {
      return closed;
    },
    get objectStoreNames() {
      return Array.from(rawDb.objectStoreNames);
    },
    close() {
      if (!closed) {
        closed = true;
        origClose();
      }
    },
    ensureStore(storeName, options = {}) {
      if (!wrapper._upgradeTx) {
        throw createDomError('InvalidStateError', 'ensureStore() must be called inside upgrade()');
      }
      if (!rawDb.objectStoreNames.contains(storeName)) {
        return wrapNativeStore(rawDb.createObjectStore(storeName, options));
      }
      return wrapper._upgradeTx.store(storeName);
    },
    deleteStore(storeName) {
      if (!wrapper._upgradeTx) {
        throw createDomError('InvalidStateError', 'deleteStore() must be called inside upgrade()');
      }
      if (rawDb.objectStoreNames.contains(storeName)) {
        rawDb.deleteObjectStore(storeName);
      }
    },
    transaction(storeNames, mode = 'readonly', fn = null) {
      const names = Array.isArray(storeNames) ? storeNames : [storeNames];
      const rawTx = rawDb.transaction(names, mode);
      const txWrapper = wrapNativeTransaction(rawTx, wrapper);
      const writeOrigin = wrapper._writeOrigin || null;
      const writeKey = wrapper._writeKey;
      wrapper._writeOrigin = null;
      wrapper._writeKey = undefined;
      if (mode !== 'readonly') {
        txWrapper.done.then(
          () => emitStoreChange(rawDb.name, names, writeKey, writeOrigin, syncTabs),
          () => {},
        );
      }
      if (typeof fn !== 'function') {
        return txWrapper;
      }
      return (async () => {
        try {
          const result = await fn(txWrapper);
          await txWrapper.done;
          return result;
        } catch (err) {
          try {
            rawTx.abort();
          } catch (_abortErr) {
            // Transaction may already be finished
          }
          throw err;
        }
      })();
    },
    get(storeName, key) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).get(key));
    },
    getKey(storeName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getKey(query));
    },
    getAll(storeName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getAll(query, count));
    },
    getAllKeys(storeName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getAllKeys(query, count));
    },
    count(storeName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).count(query));
    },
    put(storeName, value, key) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).put(value, key));
    },
    add(storeName, value, key) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).add(value, key));
    },
    putMany(storeName, values, keys = null) {
      const list = Array.isArray(values) ? values : [];
      return wrapper.transaction(storeName, 'readwrite', async (tx) => {
        const store = tx.store(storeName);
        const outKeys = [];
        for (let i = 0; i < list.length; i++) {
          const k = Array.isArray(keys) ? keys[i] : undefined;
          outKeys.push(await store.put(list[i], k));
        }
        return outKeys;
      });
    },
    delete(storeName, query) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).delete(query));
    },
    deleteMany(storeName, keys) {
      const list = Array.isArray(keys) ? keys : [];
      return wrapper.transaction(storeName, 'readwrite', async (tx) => {
        const store = tx.store(storeName);
        for (let i = 0; i < list.length; i++) {
          await store.delete(list[i]);
        }
      });
    },
    clear(storeName) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).clear());
    },
    getFromIndex(storeName, indexName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).get(query));
    },
    getAllFromIndex(storeName, indexName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).getAll(query, count));
    },
    keysFromIndex(storeName, indexName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).getAllKeys(query, count));
    },
    countFromIndex(storeName, indexName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).count(query));
    },
    iterate(storeName, options = {}) {
      const mode = options.mode || 'readonly';
      return wrapper.transaction(storeName, mode, (tx) => tx.store(storeName).iterate(options));
    },
    iterateIndex(storeName, indexName, options = {}) {
      const mode = options.mode || 'readonly';
      return wrapper.transaction(storeName, mode, (tx) => tx.store(storeName).index(indexName).iterate(options));
    },
    _upgradeTx: null,
  };

  return wrapper;
}

// --- In-Memory Fallback Database Engine ---

function buildMemoryIndexEntries(storeState, indexDef) {
  const entries = [];
  for (let i = 0; i < storeState.entries.length; i++) {
    const rec = storeState.entries[i];
    const idxVal = extractKeyPathValue(rec.value, indexDef.keyPath);
    if (idxVal === undefined) continue;
    if (indexDef.multiEntry && Array.isArray(idxVal)) {
      const seen = [];
      for (let j = 0; j < idxVal.length; j++) {
        const subKey = idxVal[j];
        if (subKey === undefined) continue;
        if (!seen.some((s) => compareIdbKeys(s, subKey) === 0)) {
          seen.push(subKey);
          entries.push({ indexKey: subKey, primaryKey: rec.key, value: rec.value });
        }
      }
    } else {
      entries.push({ indexKey: idxVal, primaryKey: rec.key, value: rec.value });
    }
  }
  entries.sort((a, b) => {
    const c = compareIdbKeys(a.indexKey, b.indexKey);
    if (c !== 0) return c;
    return compareIdbKeys(a.primaryKey, b.primaryKey);
  });
  return entries;
}

function applyDirectionAndFilter(entries, getKeyFn, options = {}) {
  const {
    range = undefined,
    direction = 'next',
    offset = 0,
    limit = Infinity,
  } = options;
  let list = entries.filter((e) => matchesQuery(getKeyFn(e), range));
  if (direction === 'prev' || direction === 'prevunique') {
    list = list.slice().reverse();
  }
  if (direction === 'nextunique' || direction === 'prevunique') {
    const deduped = [];
    for (let i = 0; i < list.length; i++) {
      const k = getKeyFn(list[i]);
      if (deduped.length === 0 || compareIdbKeys(getKeyFn(deduped[deduped.length - 1]), k) !== 0) {
        deduped.push(list[i]);
      }
    }
    list = deduped;
  }
  const start = Math.max(0, offset | 0);
  const end = Number.isFinite(limit) ? start + Math.max(0, limit | 0) : list.length;
  return list.slice(start, end);
}

function wrapMemoryIndex(storeState, indexName) {
  const getDef = () => {
    const def = storeState.indexes.get(indexName);
    if (!def) throw createDomError('NotFoundError', `Index '${indexName}' not found`);
    return def;
  };
  return {
    raw: null,
    name: indexName,
    get keyPath() {
      return getDef().keyPath;
    },
    get unique() {
      return getDef().unique;
    },
    get multiEntry() {
      return getDef().multiEntry;
    },
    async get(query) {
      const list = buildMemoryIndexEntries(storeState, getDef());
      const found = list.find((e) => matchesQuery(e.indexKey, query));
      return found ? cloneStructured(found.value) : undefined;
    },
    async getKey(query) {
      const list = buildMemoryIndexEntries(storeState, getDef());
      const found = list.find((e) => matchesQuery(e.indexKey, query));
      return found ? cloneStructured(found.primaryKey) : undefined;
    },
    async getAll(query, count) {
      const list = buildMemoryIndexEntries(storeState, getDef()).filter((e) => matchesQuery(e.indexKey, query));
      const sliced = count !== undefined ? list.slice(0, count) : list;
      return sliced.map((e) => cloneStructured(e.value));
    },
    async getAllKeys(query, count) {
      const list = buildMemoryIndexEntries(storeState, getDef()).filter((e) => matchesQuery(e.indexKey, query));
      const sliced = count !== undefined ? list.slice(0, count) : list;
      return sliced.map((e) => cloneStructured(e.primaryKey));
    },
    async count(query) {
      return buildMemoryIndexEntries(storeState, getDef()).filter((e) => matchesQuery(e.indexKey, query)).length;
    },
    async iterate(options = {}) {
      const list = applyDirectionAndFilter(
        buildMemoryIndexEntries(storeState, getDef()),
        (e) => e.indexKey,
        options,
      );
      const out = [];
      let stopped = false;
      for (let i = 0; i < list.length && !stopped; i++) {
        const entry = list[i];
        const val = options.keysOnly ? undefined : cloneStructured(entry.value);
        if (typeof options.onItem === 'function') {
          const ctrl = {
            key: cloneStructured(entry.indexKey),
            primaryKey: cloneStructured(entry.primaryKey),
            value: val,
            stop() { stopped = true; },
          };
          if (options.onItem(options.keysOnly ? ctrl.key : val, ctrl.key, ctrl) === false) stopped = true;
        } else {
          out.push(options.keysOnly ? cloneStructured(entry.primaryKey) : val);
        }
      }
      return out;
    },
  };
}

function validateUniqueIndexes(storeState, excludeIdx) {
  for (const [, idxDef] of storeState.indexes) {
    if (!idxDef.unique) continue;
    const entries = buildMemoryIndexEntries(storeState, idxDef);
    for (let i = 1; i < entries.length; i++) {
      if (compareIdbKeys(entries[i - 1].indexKey, entries[i].indexKey) === 0) {
        if (excludeIdx === undefined || compareIdbKeys(entries[i - 1].primaryKey, entries[i].primaryKey) !== 0) {
          throw createDomError('ConstraintError', `Unique index '${idxDef.name}' constraint failed`);
        }
      }
    }
  }
}

function wrapMemoryStore(storeState, txState) {
  const ensureWritable = () => {
    if (txState.mode === 'readonly') {
      throw createDomError('ReadOnlyError', `Cannot mutate store '${storeState.name}' in readonly transaction`);
    }
  };
  const insertSorted = (key, value, overwrite) => {
    const existingIdx = storeState.entries.findIndex((e) => compareIdbKeys(e.key, key) === 0);
    const prevEntry = existingIdx >= 0 ? storeState.entries[existingIdx] : null;
    if (existingIdx >= 0) {
      if (!overwrite) {
        throw createDomError('ConstraintError', `Key already exists in store '${storeState.name}'`);
      }
      storeState.entries[existingIdx] = { key, value };
    } else {
      storeState.entries.push({ key, value });
      storeState.entries.sort((a, b) => compareIdbKeys(a.key, b.key));
    }
    try {
      validateUniqueIndexes(storeState);
    } catch (err) {
      if (existingIdx >= 0) {
        storeState.entries[existingIdx] = prevEntry;
      } else {
        const insertedIdx = storeState.entries.findIndex((e) => compareIdbKeys(e.key, key) === 0);
        if (insertedIdx >= 0) storeState.entries.splice(insertedIdx, 1);
      }
      throw err;
    }
    return cloneStructured(key);
  };
  const resolveKeyForWrite = (value, explicitKey) => {
    let key = explicitKey;
    const clonedVal = cloneStructured(value);
    if (storeState.keyPath != null) {
      if (explicitKey !== undefined) {
        throw createDomError('DataError', 'Cannot supply explicit key when store uses keyPath');
      }
      key = extractKeyPathValue(clonedVal, storeState.keyPath);
      if (key === undefined && storeState.autoIncrement) {
        storeState.nextId += 1;
        key = storeState.nextId;
        assignKeyPathValue(clonedVal, storeState.keyPath, key);
      }
    } else if (key === undefined && storeState.autoIncrement) {
      storeState.nextId += 1;
      key = storeState.nextId;
    }
    if (key === undefined) {
      throw createDomError('DataError', `Missing key for store '${storeState.name}'`);
    }
    if (typeof key === 'number' && storeState.autoIncrement && key > storeState.nextId) {
      storeState.nextId = Math.floor(key);
    }
    return { key, clonedVal };
  };

  return {
    raw: null,
    name: storeState.name,
    keyPath: storeState.keyPath,
    autoIncrement: storeState.autoIncrement,
    get indexNames() {
      return Array.from(storeState.indexes.keys());
    },
    ensureIndex(indexName, keyPath, options = {}) {
      if (!storeState.indexes.has(indexName)) {
        storeState.indexes.set(indexName, {
          name: indexName,
          keyPath,
          unique: Boolean(options.unique),
          multiEntry: Boolean(options.multiEntry),
        });
      }
      return wrapMemoryIndex(storeState, indexName);
    },
    deleteIndex(indexName) {
      storeState.indexes.delete(indexName);
    },
    index(indexName) {
      if (!storeState.indexes.has(indexName)) {
        throw createDomError('NotFoundError', `Index '${indexName}' not found`);
      }
      return wrapMemoryIndex(storeState, indexName);
    },
    async get(key) {
      const found = storeState.entries.find((e) => matchesQuery(e.key, key));
      return found ? cloneStructured(found.value) : undefined;
    },
    async getKey(query) {
      const found = storeState.entries.find((e) => matchesQuery(e.key, query));
      return found ? cloneStructured(found.key) : undefined;
    },
    async getAll(query, count) {
      const matched = storeState.entries.filter((e) => matchesQuery(e.key, query));
      const sliced = count !== undefined ? matched.slice(0, count) : matched;
      return sliced.map((e) => cloneStructured(e.value));
    },
    async getAllKeys(query, count) {
      const matched = storeState.entries.filter((e) => matchesQuery(e.key, query));
      const sliced = count !== undefined ? matched.slice(0, count) : matched;
      return sliced.map((e) => cloneStructured(e.key));
    },
    async count(query) {
      return storeState.entries.filter((e) => matchesQuery(e.key, query)).length;
    },
    async put(value, key) {
      ensureWritable();
      const resolved = resolveKeyForWrite(value, key);
      return insertSorted(resolved.key, resolved.clonedVal, true);
    },
    async add(value, key) {
      ensureWritable();
      const resolved = resolveKeyForWrite(value, key);
      return insertSorted(resolved.key, resolved.clonedVal, false);
    },
    async delete(query) {
      ensureWritable();
      storeState.entries = storeState.entries.filter((e) => !matchesQuery(e.key, query));
    },
    async clear() {
      ensureWritable();
      storeState.entries = [];
    },
    async iterate(options = {}) {
      const list = applyDirectionAndFilter(storeState.entries, (e) => e.key, options);
      const out = [];
      let stopped = false;
      for (let i = 0; i < list.length && !stopped; i++) {
        const entry = list[i];
        const val = options.keysOnly ? undefined : cloneStructured(entry.value);
        if (typeof options.onItem === 'function') {
          const ctrl = {
            key: cloneStructured(entry.key),
            primaryKey: cloneStructured(entry.key),
            value: val,
            stop() { stopped = true; },
          };
          if (options.onItem(options.keysOnly ? ctrl.key : val, ctrl.key, ctrl) === false) stopped = true;
        } else {
          out.push(options.keysOnly ? cloneStructured(entry.key) : val);
        }
      }
      return out;
    },
  };
}

function snapshotMemoryStores(dbState, names) {
  const snap = new Map();
  for (let i = 0; i < names.length; i++) {
    const s = dbState.stores.get(names[i]);
    if (s) {
      snap.set(names[i], {
        name: s.name,
        keyPath: s.keyPath,
        autoIncrement: s.autoIncrement,
        nextId: s.nextId,
        entries: s.entries.map((e) => ({ key: cloneStructured(e.key), value: cloneStructured(e.value) })),
        indexes: new Map(s.indexes),
      });
    }
  }
  return snap;
}

function openMemoryDatabase(name, version, handlers = {}) {
  let dbState = MEM_DATABASES.get(name);
  const oldVersion = dbState ? dbState.version : 0;
  if (!dbState) {
    dbState = { name, version: 0, stores: new Map() };
    MEM_DATABASES.set(name, dbState);
  }
  let closed = false;
  const wrapper = {
    raw: null,
    name,
    get version() {
      return dbState.version;
    },
    get isClosed() {
      return closed;
    },
    get objectStoreNames() {
      return Array.from(dbState.stores.keys());
    },
    close() {
      closed = true;
    },
    ensureStore(storeName, options = {}) {
      if (!wrapper._upgradeTx) {
        throw createDomError('InvalidStateError', 'ensureStore() must be called inside upgrade()');
      }
      if (!dbState.stores.has(storeName)) {
        dbState.stores.set(storeName, {
          name: storeName,
          keyPath: options.keyPath !== undefined ? options.keyPath : null,
          autoIncrement: Boolean(options.autoIncrement),
          nextId: 0,
          entries: [],
          indexes: new Map(),
        });
      }
      return wrapper._upgradeTx.store(storeName);
    },
    deleteStore(storeName) {
      if (!wrapper._upgradeTx) {
        throw createDomError('InvalidStateError', 'deleteStore() must be called inside upgrade()');
      }
      dbState.stores.delete(storeName);
    },
    transaction(storeNames, mode = 'readonly', fn = null) {
      if (closed) throw createDomError('InvalidStateError', 'Database connection is closed');
      const names = Array.isArray(storeNames) ? storeNames : [storeNames];
      for (let i = 0; i < names.length; i++) {
        if (!dbState.stores.has(names[i])) {
          throw createDomError('NotFoundError', `Object store '${names[i]}' not found`);
        }
      }
      const syncTabs = Boolean(handlers && handlers.syncTabs);
      const writeOrigin = wrapper._writeOrigin || null;
      const writeKey = wrapper._writeKey;
      wrapper._writeOrigin = null;
      wrapper._writeKey = undefined;
      const snapshot = mode !== 'readonly' ? snapshotMemoryStores(dbState, names) : null;
      const txState = { mode, aborted: false };
      let resolveDone;
      let rejectDone;
      const donePromise = new Promise((res, rej) => {
        resolveDone = res;
        rejectDone = rej;
      });
      if (mode !== 'readonly') {
        donePromise.then(
          () => emitStoreChange(name, names, writeKey, writeOrigin, syncTabs),
          () => {},
        );
      }
      const txWrapper = {
        raw: null,
        db: wrapper,
        mode,
        objectStoreNames: names.slice(),
        done: donePromise,
        store(storeName) {
          const st = dbState.stores.get(storeName);
          if (!st) throw createDomError('NotFoundError', `Object store '${storeName}' not found`);
          return wrapMemoryStore(st, txState);
        },
        abort() {
          if (!txState.aborted) {
            txState.aborted = true;
            if (snapshot) {
              for (const [k, v] of snapshot) dbState.stores.set(k, v);
            }
            rejectDone(createDomError('AbortError', 'Transaction aborted'));
          }
        },
      };
      if (typeof fn !== 'function') {
        queueMicrotask(() => {
          if (!txState.aborted) resolveDone();
        });
        return txWrapper;
      }
      return (async () => {
        try {
          const out = await fn(txWrapper);
          if (!txState.aborted) resolveDone();
          await donePromise;
          return out;
        } catch (err) {
          txWrapper.abort();
          throw err;
        }
      })();
    },
    get(storeName, key) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).get(key));
    },
    getKey(storeName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getKey(query));
    },
    getAll(storeName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getAll(query, count));
    },
    getAllKeys(storeName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).getAllKeys(query, count));
    },
    count(storeName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).count(query));
    },
    put(storeName, value, key) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).put(value, key));
    },
    add(storeName, value, key) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).add(value, key));
    },
    putMany(storeName, values, keys = null) {
      const list = Array.isArray(values) ? values : [];
      return wrapper.transaction(storeName, 'readwrite', async (tx) => {
        const store = tx.store(storeName);
        const outKeys = [];
        for (let i = 0; i < list.length; i++) {
          const k = Array.isArray(keys) ? keys[i] : undefined;
          outKeys.push(await store.put(list[i], k));
        }
        return outKeys;
      });
    },
    delete(storeName, query) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).delete(query));
    },
    deleteMany(storeName, keys) {
      const list = Array.isArray(keys) ? keys : [];
      return wrapper.transaction(storeName, 'readwrite', async (tx) => {
        const store = tx.store(storeName);
        for (let i = 0; i < list.length; i++) {
          await store.delete(list[i]);
        }
      });
    },
    clear(storeName) {
      return wrapper.transaction(storeName, 'readwrite', (tx) => tx.store(storeName).clear());
    },
    getFromIndex(storeName, indexName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).get(query));
    },
    getAllFromIndex(storeName, indexName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).getAll(query, count));
    },
    keysFromIndex(storeName, indexName, query, count) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).getAllKeys(query, count));
    },
    countFromIndex(storeName, indexName, query) {
      return wrapper.transaction(storeName, 'readonly', (tx) => tx.store(storeName).index(indexName).count(query));
    },
    iterate(storeName, options = {}) {
      const mode = options.mode || 'readonly';
      return wrapper.transaction(storeName, mode, (tx) => tx.store(storeName).iterate(options));
    },
    iterateIndex(storeName, indexName, options = {}) {
      const mode = options.mode || 'readonly';
      return wrapper.transaction(storeName, mode, (tx) => tx.store(storeName).index(indexName).iterate(options));
    },
    _upgradeTx: null,
  };

  if (version > oldVersion) {
    const prevStores = snapshotMemoryStores(dbState, Array.from(dbState.stores.keys()));
    const txState = { mode: 'versionchange', aborted: false };
    const upgradeTx = {
      raw: null,
      db: wrapper,
      mode: 'versionchange',
      get objectStoreNames() {
        return Array.from(dbState.stores.keys());
      },
      done: Promise.resolve(),
      store(storeName) {
        const st = dbState.stores.get(storeName);
        if (!st) throw createDomError('NotFoundError', `Object store '${storeName}' not found`);
        return wrapMemoryStore(st, txState);
      },
      abort() {
        txState.aborted = true;
        dbState.stores = prevStores;
        dbState.version = oldVersion;
      },
    };
    dbState.version = version;
    wrapper._upgradeTx = upgradeTx;
    try {
      if (typeof handlers.upgrade === 'function') {
        handlers.upgrade(wrapper, oldVersion, version, upgradeTx);
      }
      wrapper._upgradeTx = null;
      if (txState.aborted) {
        return Promise.reject(createDomError('AbortError', 'Upgrade transaction aborted'));
      }
    } catch (err) {
      upgradeTx.abort();
      wrapper._upgradeTx = null;
      return Promise.reject(err);
    }
  }

  return Promise.resolve(wrapper);
}

/**
 * Open an IndexedDB database with Promise ergonomics and schema upgrade helpers.
 */
export function openDB(name, version = 1, handlers = {}) {
  if (!name || typeof name !== 'string') {
    return Promise.reject(createDomError('TypeError', 'openDB(name, ...) requires a non-empty database name'));
  }
  const targetVersion = Number.isInteger(version) && version >= 1 ? version : 1;

  if (!hasNativeIndexedDB()) {
    if (handlers && handlers.fallback === 'memory') {
      return openMemoryDatabase(name, targetVersion, handlers);
    }
    return Promise.reject(createDomError('NotSupportedError', 'IndexedDB is not supported in this environment'));
  }

  return new Promise((resolve, reject) => {
    let req;
    try {
      req = indexedDB.open(name, targetVersion);
    } catch (err) {
      if (handlers && handlers.fallback === 'memory') {
        openMemoryDatabase(name, targetVersion, handlers).then(resolve, reject);
        return;
      }
      reject(err);
      return;
    }

    let upgradeError = null;
    let wrapper = null;

    req.onupgradeneeded = (event) => {
      const rawDb = req.result;
      const rawTx = req.transaction;
      wrapper = wrapNativeDatabase(rawDb, handlers);
      const txWrapper = wrapNativeTransaction(rawTx, wrapper);
      wrapper._upgradeTx = txWrapper;

      if (typeof handlers.upgrade === 'function') {
        try {
          const maybePromise = handlers.upgrade(
            wrapper,
            event.oldVersion,
            event.newVersion === null ? targetVersion : event.newVersion,
            txWrapper,
          );
          if (maybePromise && typeof maybePromise.then === 'function') {
            maybePromise.catch((err) => {
              upgradeError = err;
              try { rawTx.abort(); } catch (_e) {}
            });
          }
        } catch (err) {
          upgradeError = err;
          try { rawTx.abort(); } catch (_e) {}
        }
      }
      wrapper._upgradeTx = null;
    };

    req.onblocked = (event) => {
      if (typeof handlers.blocked === 'function') {
        handlers.blocked(event.oldVersion, event.newVersion, event);
      }
    };

    req.onsuccess = () => {
      const rawDb = req.result;
      const db = wrapper || wrapNativeDatabase(rawDb, handlers);
      db._upgradeTx = null;

      rawDb.onversionchange = (event) => {
        if (typeof handlers.blocking === 'function') {
          handlers.blocking(event.oldVersion, event.newVersion, event);
          return;
        }
        db.close();
      };

      rawDb.onclose = () => {
        if (!db.isClosed && typeof handlers.terminated === 'function') {
          handlers.terminated();
        }
      };

      if (upgradeError) {
        reject(upgradeError);
        return;
      }
      resolve(db);
    };

    req.onerror = () => {
      reject(upgradeError || req.error || createDomError('UnknownError', `Failed to open IndexedDB '${name}'`));
    };
  });
}

/**
 * Delete an IndexedDB database by name.
 */
export function deleteDB(name, options = {}) {
  if (!name || typeof name !== 'string') {
    return Promise.reject(createDomError('TypeError', 'deleteDB(name) requires a non-empty database name'));
  }

  if (!hasNativeIndexedDB()) {
    if (options && options.fallback === 'memory') {
      MEM_DATABASES.delete(name);
      return Promise.resolve();
    }
    return Promise.reject(createDomError('NotSupportedError', 'IndexedDB is not supported in this environment'));
  }

  return new Promise((resolve, reject) => {
    const req = indexedDB.deleteDatabase(name);
    req.onsuccess = () => resolve();
    req.onerror = () => reject(req.error || createDomError('UnknownError', `Failed to delete IndexedDB '${name}'`));
    req.onblocked = (event) => {
      if (typeof options.blocked === 'function') {
        options.blocked(event.oldVersion, event.newVersion, event);
      }
    };
  });
}

/**
 * List available IndexedDB database descriptors when supported by the browser.
 */
export async function listDatabases() {
  if (!hasNativeIndexedDB()) {
    return Array.from(MEM_DATABASES.values()).map((d) => ({ name: d.name, version: d.version }));
  }
  if (typeof indexedDB.databases === 'function') {
    return indexedDB.databases();
  }
  return [];
}

function normalizeHookArgs(dbOrOpts, storeName, key, defaultValue, options) {
  if (dbOrOpts && typeof dbOrOpts === 'object' && !Array.isArray(dbOrOpts)) {
    const cfg = dbOrOpts;
    return {
      dbName: cfg.db || cfg.name || 'erm-default',
      storeName: cfg.store || cfg.storeName || 'kv',
      key: cfg.key !== undefined ? cfg.key : 'default',
      defaultValue: cfg.defaultValue !== undefined ? cfg.defaultValue : null,
      options: cfg,
    };
  }
  return {
    dbName: dbOrOpts,
    storeName,
    key,
    defaultValue,
    options: options || {},
  };
}

function buildDefaultUpgrade(storeName, userUpgrade, storesSchema) {
  return (db, oldVersion, newVersion, tx) => {
    if (storesSchema && typeof storesSchema === 'object') {
      const names = Object.keys(storesSchema);
      for (let i = 0; i < names.length; i++) {
        const sName = names[i];
        const sCfg = storesSchema[sName] || {};
        const store = db.ensureStore(sName, {
          keyPath: sCfg.keyPath !== undefined ? sCfg.keyPath : null,
          autoIncrement: Boolean(sCfg.autoIncrement),
        });
        if (sCfg.indexes && typeof sCfg.indexes === 'object') {
          const idxNames = Object.keys(sCfg.indexes);
          for (let j = 0; j < idxNames.length; j++) {
            const iName = idxNames[j];
            const iCfg = sCfg.indexes[iName] || {};
            const kp = iCfg.keyPath !== undefined ? iCfg.keyPath : iName;
            store.ensureIndex(iName, kp, {
              unique: Boolean(iCfg.unique),
              multiEntry: Boolean(iCfg.multiEntry),
            });
          }
        }
      }
    }
    if (typeof userUpgrade === 'function') {
      userUpgrade(db, oldVersion, newVersion, tx);
    }
    if (storeName && !db.objectStoreNames.includes(storeName)) {
      db.ensureStore(storeName);
    }
  };
}

/**
 * Create a reactive ERM signal persisted to an IndexedDB key with async hydration,
 * coalesced writes, write-epoch race protection, and optional BroadcastChannel tab sync.
 */
export function useIndexedDB(dbOrOpts, storeName, key, defaultValue, options = {}) {
  const parsed = normalizeHookArgs(dbOrOpts, storeName, key, defaultValue, options);
  const opts = parsed.options || {};
  const dbName = parsed.dbName;
  const targetStore = parsed.storeName;
  const targetKey = parsed.key;
  const version = Number.isInteger(opts.version) && opts.version >= 1 ? opts.version : 1;
  const debounceMs = typeof opts.debounceMs === 'number' && opts.debounceMs >= 0 ? opts.debounceMs : 0;
  const syncTabs = Boolean(opts.syncTabs);
  const fallback = opts.fallback !== undefined ? opts.fallback : (BROWSER ? null : 'memory');
  const hmrKey = opts.hmrKey || ('__erm_idb:' + dbName + ':' + targetStore + ':' + String(targetKey));

  const state = erm.init(cloneStructured(parsed.defaultValue), hmrKey);

  if (state.__ermIdbMeta) {
    const meta = state.__ermIdbMeta;
    meta.updateCallbacks(opts);
    meta.attachLifecycle();
    return state;
  }

  HOOK_SEQ += 1;
  const hookOrigin = 'erm-hook-' + HOOK_SEQ;
  const [getReady, setReady] = createSignal(false);
  const [getLoading, setLoading] = createSignal(true);
  const [getError, setError] = createSignal(null);

  let writeEpoch = 0;
  let hydrated = false;
  let disposed = false;
  let dbPromise = null;
  let persistTimer = null;
  let pendingValue = undefined;
  let hasPendingWrite = false;
  let flushWaiters = [];
  let onLoadCb = opts.onLoad || null;
  let onErrorCb = opts.onError || null;
  let onSyncCb = opts.onSync || null;
  const rawSet = state._set;

  const getOpenDb = () => {
    if (!dbPromise) {
      dbPromise = openDB(dbName, version, {
        upgrade: buildDefaultUpgrade(targetStore, opts.upgrade, opts.stores),
        fallback,
        syncTabs,
        terminated: () => {
          dbPromise = null;
        },
      }).catch((err) => {
        dbPromise = null;
        throw err;
      });
    }
    return dbPromise;
  };

  const resolveWaiters = (err) => {
    const waiters = flushWaiters;
    flushWaiters = [];
    for (let i = 0; i < waiters.length; i++) {
      if (err) waiters[i].reject(err);
      else waiters[i].resolve();
    }
  };

  const commitPendingWrite = async () => {
    if (!hasPendingWrite) {
      resolveWaiters(null);
      return;
    }
    const valToWrite = pendingValue;
    hasPendingWrite = false;
    pendingValue = undefined;
    try {
      const db = await getOpenDb();
      const encoded = typeof opts.serialize === 'function'
        ? opts.serialize(valToWrite)
        : cloneStructured(valToWrite);
      db._writeOrigin = hookOrigin;
      db._writeKey = targetKey;
      await db.put(targetStore, encoded, targetKey);
      if (hasPendingWrite) {
        await commitPendingWrite();
      } else {
        resolveWaiters(null);
      }
    } catch (err) {
      setError(err);
      if (typeof onErrorCb === 'function') onErrorCb(err);
      resolveWaiters(err);
    }
  };

  const schedulePersist = (nextVal) => {
    pendingValue = cloneStructured(nextVal);
    hasPendingWrite = true;
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    if (debounceMs <= 0) {
      queueMicrotask(() => {
        if (persistTimer === null && hasPendingWrite) {
          commitPendingWrite();
        }
      });
    } else {
      persistTimer = setTimeout(() => {
        persistTimer = null;
        commitPendingWrite();
      }, debounceMs);
    }
  };

  const flush = () => {
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    if (!hasPendingWrite) return Promise.resolve();
    return new Promise((resolve, reject) => {
      flushWaiters.push({ resolve, reject });
      commitPendingWrite();
    });
  };

  const loadFromStore = (isReload = false) => {
    const readEpoch = writeEpoch;
    setLoading(true);
    const p = (async () => {
      try {
        const db = await getOpenDb();
        const stored = await db.get(targetStore, targetKey);
        if (disposed) return;
        if (isReload || writeEpoch === readEpoch) {
          if (stored !== undefined) {
            const decoded = typeof opts.deserialize === 'function' ? opts.deserialize(stored) : stored;
            untrack(() => rawSet(decoded));
            if (typeof onLoadCb === 'function') onLoadCb(decoded);
          }
        }
        hydrated = true;
        setReady(true);
        setLoading(false);
        setError(null);
      } catch (err) {
        if (!disposed) {
          hydrated = true;
          setError(err);
          setReady(true);
          setLoading(false);
          if (typeof onErrorCb === 'function') onErrorCb(err);
        }
      }
    })();
    trackPromise(p);
    return p;
  };

  const remove = async () => {
    writeEpoch += 1;
    hasPendingWrite = false;
    pendingValue = undefined;
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    rawSet(cloneStructured(parsed.defaultValue));
    try {
      const db = await getOpenDb();
      db._writeOrigin = hookOrigin;
      db._writeKey = targetKey;
      await db.delete(targetStore, targetKey);
    } catch (err) {
      setError(err);
      if (typeof onErrorCb === 'function') onErrorCb(err);
    }
  };

  state._set = (nextVal) => {
    writeEpoch += 1;
    rawSet(nextVal);
    if (hydrated || opts.persistBeforeHydrate !== false) {
      schedulePersist(nextVal);
    }
  };

  const attachLifecycle = () => {
    disposed = false;
    const unsubStore = subscribeStore(dbName, targetStore, (evt) => {
      if (evt.sourceOrigin === hookOrigin) return;
      if (evt.key !== undefined && compareIdbKeys(evt.key, targetKey) !== 0) return;
      loadFromStore(true).then(() => {
        if (evt.remote && typeof onSyncCb === 'function') {
          onSyncCb(untrack(() => erm.get(state)));
        }
      });
    });
    const unsubTab = syncTabs ? attachTabChannel(dbName) : () => {};
    onCleanup(() => {
      disposed = true;
      unsubStore();
      unsubTab();
      if (persistTimer !== null) {
        clearTimeout(persistTimer);
        persistTimer = null;
        if (hasPendingWrite) {
          commitPendingWrite();
        }
      }
    });
  };

  Object.defineProperty(state, 'ready', {
    get() { return getReady(); },
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, 'loading', {
    get() { return getLoading(); },
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, 'error', {
    get() { return getError(); },
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, 'flush', {
    value: flush,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, 'reload', {
    value: () => loadFromStore(true),
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, 'remove', {
    value: remove,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(state, '__ermIdbMeta', {
    value: {
      updateCallbacks(nextOpts) {
        if (nextOpts) {
          onLoadCb = nextOpts.onLoad || null;
          onErrorCb = nextOpts.onError || null;
          onSyncCb = nextOpts.onSync || null;
        }
      },
      attachLifecycle,
      get hydrated() { return hydrated; },
    },
    enumerable: false,
    configurable: true,
  });

  attachLifecycle();
  loadFromStore(false);

  return state;
}

/**
 * Reactive IndexedDB collection/index query resource matching ERM createResource tuple semantics.
 */
export function useIndexedDBQuery(dbOrName, storeName, options = {}) {
  let dbName = dbOrName;
  let targetStore = storeName;
  let opts = options || {};
  if (dbOrName && typeof dbOrName === 'object' && !Array.isArray(dbOrName)) {
    opts = storeName && typeof storeName === 'object' ? storeName : opts;
    dbName = dbOrName.name || dbOrName.db || 'erm-default';
    targetStore = opts.store || opts.storeName || targetStore;
    if (!opts.upgrade && typeof dbOrName._buildUpgrade === 'function') {
      opts = { ...opts, upgrade: dbOrName._buildUpgrade, version: dbOrName.version || opts.version };
    }
  }

  const initial = opts.initialValue !== undefined ? cloneStructured(opts.initialValue) : [];
  const [rows, setRows] = createSignal(initial);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal(undefined);

  const version = Number.isInteger(opts.version) && opts.version >= 1 ? opts.version : 1;
  const syncTabs = Boolean(opts.syncTabs);
  const fallback = opts.fallback !== undefined ? opts.fallback : (BROWSER ? null : 'memory');

  let activeReqId = 0;
  let disposed = false;
  let dbPromise = null;

  const getOpenDb = () => {
    if (!dbPromise) {
      dbPromise = openDB(dbName, version, {
        upgrade: buildDefaultUpgrade(targetStore, opts.upgrade, opts.stores),
        fallback,
        syncTabs,
        terminated: () => {
          dbPromise = null;
        },
      }).catch((err) => {
        dbPromise = null;
        throw err;
      });
    }
    return dbPromise;
  };

  const refetch = () => {
    const reqId = ++activeReqId;
    setLoading(true);
    setError(undefined);

    const resolvedRange = typeof opts.range === 'function' ? opts.range() : opts.range;
    const resolvedIndex = typeof opts.index === 'function' ? opts.index() : opts.index;
    const resolvedDirection = typeof opts.direction === 'function' ? opts.direction() : (opts.direction || 'next');
    const resolvedLimit = typeof opts.limit === 'function' ? opts.limit() : opts.limit;

    const p = (async () => {
      try {
        const db = await getOpenDb();
        let data;
        if (resolvedIndex) {
          if (resolvedDirection === 'next' && typeof opts.filter !== 'function') {
            data = await db.getAllFromIndex(targetStore, resolvedIndex, resolvedRange, resolvedLimit);
          } else {
            data = await db.iterateIndex(targetStore, resolvedIndex, {
              range: resolvedRange,
              direction: resolvedDirection,
              limit: resolvedLimit !== undefined ? resolvedLimit : Infinity,
            });
          }
        } else if (resolvedDirection === 'next' && typeof opts.filter !== 'function') {
          data = await db.getAll(targetStore, resolvedRange, resolvedLimit);
        } else {
          data = await db.iterate(targetStore, {
            range: resolvedRange,
            direction: resolvedDirection,
            limit: resolvedLimit !== undefined ? resolvedLimit : Infinity,
          });
        }
        if (disposed || reqId !== activeReqId) return;
        let out = Array.isArray(data) ? data : [];
        if (typeof opts.filter === 'function') {
          out = out.filter(opts.filter);
        }
        if (typeof opts.map === 'function') {
          out = out.map(opts.map);
        }
        batch(() => {
          setRows(out);
          setLoading(false);
        });
      } catch (err) {
        if (!disposed && reqId === activeReqId) {
          batch(() => {
            setError(err);
            setLoading(false);
          });
        }
      }
    })();
    trackPromise(p);
    return p;
  };

  if (typeof opts.deps === 'function') {
    createEffect(() => {
      opts.deps();
      refetch();
    });
  } else {
    refetch();
  }

  const unsubStore = subscribeStore(dbName, targetStore, () => {
    refetch();
  });
  const unsubTab = syncTabs ? attachTabChannel(dbName) : () => {};

  onCleanup(() => {
    disposed = true;
    unsubStore();
    unsubTab();
  });

  return [rows, {
    loading,
    error,
    refetch,
    mutate: (val) => setRows(val),
  }];
}

/**
 * Declarative IndexedDB schema store factory with automatic upgrades and version migrations.
 */
export function createIndexedDBStore(config) {
  if (!config || !config.name) {
    throw createDomError('TypeError', 'createIndexedDBStore({ name, ... }) requires a database name');
  }
  const dbName = config.name;
  const version = Number.isInteger(config.version) && config.version >= 1 ? config.version : 1;
  const syncTabs = Boolean(config.syncTabs);
  const fallback = config.fallback !== undefined ? config.fallback : (BROWSER ? null : 'memory');

  const buildUpgrade = (db, oldVersion, newVersion, tx) => {
    if (config.stores && typeof config.stores === 'object') {
      const storeNames = Object.keys(config.stores);
      for (let i = 0; i < storeNames.length; i++) {
        const sName = storeNames[i];
        const sCfg = config.stores[sName] || {};
        const store = db.ensureStore(sName, {
          keyPath: sCfg.keyPath !== undefined ? sCfg.keyPath : null,
          autoIncrement: Boolean(sCfg.autoIncrement),
        });
        if (sCfg.indexes && typeof sCfg.indexes === 'object') {
          const idxNames = Object.keys(sCfg.indexes);
          for (let j = 0; j < idxNames.length; j++) {
            const iName = idxNames[j];
            const iCfg = sCfg.indexes[iName] || {};
            const kp = iCfg.keyPath !== undefined ? iCfg.keyPath : iName;
            store.ensureIndex(iName, kp, {
              unique: Boolean(iCfg.unique),
              multiEntry: Boolean(iCfg.multiEntry),
            });
          }
        }
      }
    }
    if (config.versions && typeof config.versions === 'object') {
      for (let v = oldVersion + 1; v <= newVersion; v++) {
        const migrate = config.versions[v];
        if (typeof migrate === 'function') {
          migrate(db, tx);
        }
      }
    }
    if (typeof config.upgrade === 'function') {
      config.upgrade(db, oldVersion, newVersion, tx);
    }
  };

  let cachedPromise = null;

  const open = () => {
    if (!cachedPromise) {
      cachedPromise = openDB(dbName, version, {
        upgrade: buildUpgrade,
        syncTabs,
        fallback,
        blocked: config.blocked,
        blocking: config.blocking,
        terminated: () => {
          cachedPromise = null;
          if (typeof config.terminated === 'function') config.terminated();
        },
      }).catch((err) => {
        cachedPromise = null;
        throw err;
      });
    }
    return cachedPromise;
  };

  const close = async () => {
    if (!cachedPromise) return;
    const p = cachedPromise;
    cachedPromise = null;
    const db = await p;
    db.close();
  };

  const deleteDatabase = async () => {
    await close();
    return deleteDB(dbName, { fallback, blocked: config.blocked });
  };

  const store = (storeName) => ({
    get: (k) => open().then((db) => db.get(storeName, k)),
    getKey: (q) => open().then((db) => db.getKey(storeName, q)),
    getAll: (q, count) => open().then((db) => db.getAll(storeName, q, count)),
    getAllKeys: (q, count) => open().then((db) => db.getAllKeys(storeName, q, count)),
    count: (q) => open().then((db) => db.count(storeName, q)),
    put: (val, k) => open().then((db) => db.put(storeName, val, k)),
    add: (val, k) => open().then((db) => db.add(storeName, val, k)),
    putMany: (vals, keys) => open().then((db) => db.putMany(storeName, vals, keys)),
    delete: (q) => open().then((db) => db.delete(storeName, q)),
    deleteMany: (keys) => open().then((db) => db.deleteMany(storeName, keys)),
    clear: () => open().then((db) => db.clear(storeName)),
    getFromIndex: (idx, q) => open().then((db) => db.getFromIndex(storeName, idx, q)),
    getAllFromIndex: (idx, q, count) => open().then((db) => db.getAllFromIndex(storeName, idx, q, count)),
    keysFromIndex: (idx, q, count) => open().then((db) => db.keysFromIndex(storeName, idx, q, count)),
    countFromIndex: (idx, q) => open().then((db) => db.countFromIndex(storeName, idx, q)),
    iterate: (opts) => open().then((db) => db.iterate(storeName, opts)),
    iterateIndex: (idx, opts) => open().then((db) => db.iterateIndex(storeName, idx, opts)),
  });

  return {
    name: dbName,
    version,
    _buildUpgrade: buildUpgrade,
    open,
    close,
    deleteDatabase,
    transaction: (storeNames, mode, fn) => open().then((db) => db.transaction(storeNames, mode, fn)),
    store,
    useKey: (storeName, k, defaultVal, opts = {}) =>
      useIndexedDB(dbName, storeName, k, defaultVal, {
        version,
        upgrade: buildUpgrade,
        syncTabs,
        fallback,
        ...opts,
      }),
    useQuery: (storeName, opts = {}) =>
      useIndexedDBQuery(dbName, storeName, {
        version,
        upgrade: buildUpgrade,
        syncTabs,
        fallback,
        ...opts,
      }),
  };
}

export const idb = {
  isIndexedDBSupported,
  openDB,
  deleteDB,
  listDatabases,
  keyRange,
  useIndexedDB,
  useIndexedDBQuery,
  createIndexedDBStore,
};
