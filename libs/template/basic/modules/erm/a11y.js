// Eronom Native Accessibility & WAI-ARIA Primitives
// Fine-grained DOM bindings, focus management, overlay layering, roving focus, and live announcements

import {
  BROWSER,
  createRenderEffect,
  onCleanup,
  batch,
  resolveDomTarget,
} from './runtime.js';

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
  '[contenteditable="true"]',
].join(',');

/**
 * Resolve an Element, selector, or ERM target ID string into a DOM Element.
 */
export function resolveTarget(target) {
  if (!BROWSER || !target) return null;
  if (typeof target === 'function') return resolveTarget(target());
  if (typeof target !== 'string') return target;
  if (target.startsWith('#') || target.startsWith('.') || target.startsWith('[')) {
    return document.querySelector(target);
  }
  return resolveDomTarget(target);
}

function resolveTargetList(targets) {
  if (!BROWSER || !targets) return [];
  const raw = typeof targets === 'function' ? targets() : targets;
  if (typeof raw === 'string') {
    return Array.from(document.querySelectorAll(raw));
  }
  if (!Array.isArray(raw)) {
    return Array.from(raw || []);
  }
  const out = [];
  for (let i = 0; i < raw.length; i++) {
    const el = resolveTarget(raw[i]);
    if (el) out.push(el);
  }
  return out;
}

function normalizeEventKey(key) {
  if (key.startsWith('on:')) return key.slice(3).toLowerCase();
  if (key.startsWith('on') && key.length > 2) return key.slice(2).toLowerCase();
  return null;
}

function applySingleAttr(el, key, val) {
  if (key === 'className' || key === 'class') {
    const nextClass = val == null || val === false ? '' : String(val);
    if (el.className !== nextClass) el.className = nextClass;
    return;
  }
  if (key === 'style') {
    if (typeof val === 'string') {
      el.style.cssText = val;
    } else if (val && typeof val === 'object') {
      for (const [prop, styleVal] of Object.entries(val)) {
        if (styleVal == null || styleVal === false) {
          el.style[prop] = '';
        } else {
          el.style[prop] = String(styleVal);
        }
      }
    } else {
      el.removeAttribute('style');
    }
    return;
  }
  if (key === 'value') {
    const nextVal = val ?? '';
    if (el.value !== nextVal) el.value = nextVal;
    return;
  }
  if (key === 'checked') {
    el.checked = Boolean(val);
    return;
  }
  if (key.startsWith('aria-') && typeof val === 'boolean') {
    el.setAttribute(key, val ? 'true' : 'false');
    return;
  }
  if (val === false || val === null || val === undefined) {
    el.removeAttribute(key);
    return;
  }
  el.setAttribute(key, val === true ? '' : String(val));
}

/**
 * Reactively bind ARIA attributes, classes, styles, and event listeners to a DOM element.
 */
export function spreadAttrs(target, propsOrAccessor) {
  if (!BROWSER) return () => {};
  let appliedAttrs = new Set();
  let attachedListeners = new Map();

  const clearListeners = () => {
    for (const [evName, entry] of attachedListeners.entries()) {
      entry.el.removeEventListener(evName, entry.fn);
    }
    attachedListeners.clear();
  };

  const applyProps = (el, nextProps) => {
    if (!el || !nextProps) return;
    const nextAttrs = new Set();
    const seenEvents = new Set();

    for (const [rawKey, val] of Object.entries(nextProps)) {
      const evName = normalizeEventKey(rawKey);
      if (evName && typeof val === 'function') {
        seenEvents.add(evName);
        const prev = attachedListeners.get(evName);
        if (!prev || prev.el !== el || prev.raw !== val) {
          if (prev) prev.el.removeEventListener(evName, prev.fn);
          const wrapped = (event) => batch(() => val(event));
          el.addEventListener(evName, wrapped);
          attachedListeners.set(evName, { el, fn: wrapped, raw: val });
        }
        continue;
      }
      nextAttrs.add(rawKey);
      applySingleAttr(el, rawKey, val);
    }

    for (const prevKey of appliedAttrs) {
      if (!nextAttrs.has(prevKey)) {
        if (prevKey === 'className' || prevKey === 'class') el.removeAttribute('class');
        else el.removeAttribute(prevKey);
      }
    }
    for (const [evName, entry] of attachedListeners.entries()) {
      if (!seenEvents.has(evName)) {
        entry.el.removeEventListener(evName, entry.fn);
        attachedListeners.delete(evName);
      }
    }
    appliedAttrs = nextAttrs;
  };

  if (typeof propsOrAccessor === 'function') {
    createRenderEffect(() => {
      const el = resolveTarget(target);
      if (!el) return;
      applyProps(el, propsOrAccessor());
    });
  } else {
    const el = resolveTarget(target);
    if (el) applyProps(el, propsOrAccessor);
  }

  onCleanup(clearListeners);
  return clearListeners;
}

// --- Shared Dismissable Overlay Layer Stack ---
const layerStack = [];
let globalLayerListenersActive = false;

function handleGlobalLayerKeydown(event) {
  if (event.key !== 'Escape' || layerStack.length === 0) return;
  const top = layerStack[layerStack.length - 1];
  if (!top || (typeof top.isOpen === 'function' && !top.isOpen())) return;
  if (top.closeOnEscape === false) return;
  event.stopPropagation();
  event.preventDefault();
  top.onDismiss?.('escape', event);
}

function handleGlobalLayerPointerDown(event) {
  if (layerStack.length === 0) return;
  const top = layerStack[layerStack.length - 1];
  if (!top || (typeof top.isOpen === 'function' && !top.isOpen())) return;
  if (top.closeOnOutside === false) return;

  const targetNode = event.target;
  const panelEl = resolveTarget(top.node);
  if (panelEl && targetNode instanceof Node && panelEl.contains(targetNode)) {
    return;
  }
  const ignoreNodes = Array.isArray(top.ignore) ? top.ignore : [top.ignore];
  for (let i = 0; i < ignoreNodes.length; i++) {
    const ignEl = resolveTarget(ignoreNodes[i]);
    if (ignEl && targetNode instanceof Node && ignEl.contains(targetNode)) {
      return;
    }
  }
  top.onDismiss?.('outside', event);
}

function syncGlobalLayerListeners() {
  if (!BROWSER) return;
  if (layerStack.length > 0 && !globalLayerListenersActive) {
    document.addEventListener('keydown', handleGlobalLayerKeydown, true);
    document.addEventListener('pointerdown', handleGlobalLayerPointerDown, true);
    globalLayerListenersActive = true;
  } else if (layerStack.length === 0 && globalLayerListenersActive) {
    document.removeEventListener('keydown', handleGlobalLayerKeydown, true);
    document.removeEventListener('pointerdown', handleGlobalLayerPointerDown, true);
    globalLayerListenersActive = false;
  }
}

/**
 * Register a dismissable overlay layer on the shared Escape / pointer-outside stack.
 */
export function registerLayer(options) {
  if (!BROWSER) return () => {};
  const entry = {
    node: options.node,
    ignore: options.ignore || null,
    isOpen: options.isOpen || (() => true),
    onDismiss: options.onDismiss,
    closeOnEscape: options.closeOnEscape !== false,
    closeOnOutside: options.closeOnOutside !== false,
  };

  let active = false;
  const removeEntry = () => {
    if (!active) return;
    const idx = layerStack.indexOf(entry);
    if (idx !== -1) layerStack.splice(idx, 1);
    active = false;
    syncGlobalLayerListeners();
  };

  createRenderEffect(() => {
    const open = Boolean(typeof entry.isOpen === 'function' ? entry.isOpen() : entry.isOpen);
    if (open && !active) {
      layerStack.push(entry);
      active = true;
      syncGlobalLayerListeners();
    } else if (!open && active) {
      removeEntry();
    }
  });

  onCleanup(removeEntry);
  return removeEntry;
}

// --- Focus Management & Modal Focus Trap ---
function isElementVisible(el) {
  if (!el || el.hasAttribute('hidden') || el.closest('[hidden], [inert]')) return false;
  if (typeof window !== 'undefined' && window.getComputedStyle) {
    const cs = window.getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden') return false;
  }
  return true;
}

export function getFocusableElements(container) {
  if (!container) return [];
  return Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR)).filter(isElementVisible);
}

/**
 * Trap Tab / Shift+Tab focus within a container while active and restore focus on close.
 */
export function trapFocus(containerTarget, options = {}) {
  if (!BROWSER) return () => {};
  let previouslyFocused = null;
  let activeContainer = null;

  const onKeyDown = (event) => {
    if (event.key !== 'Tab' || !activeContainer) return;
    const focusables = getFocusableElements(activeContainer);
    if (focusables.length === 0) {
      event.preventDefault();
      if (typeof activeContainer.focus === 'function') {
        activeContainer.focus();
      }
      return;
    }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const current = document.activeElement;

    if (event.shiftKey) {
      if (current === first || !activeContainer.contains(current)) {
        event.preventDefault();
        last.focus();
      }
    } else if (current === last || !activeContainer.contains(current)) {
      event.preventDefault();
      first.focus();
    }
  };

  const deactivate = (restore = true) => {
    if (activeContainer) {
      activeContainer.removeEventListener('keydown', onKeyDown);
      activeContainer = null;
    }
    if (restore && options.restoreFocus !== false) {
      const targetReturn = resolveTarget(options.returnFocus) || previouslyFocused;
      if (targetReturn && typeof targetReturn.focus === 'function' && targetReturn.isConnected) {
        queueMicrotask(() => targetReturn.focus());
      }
    }
    previouslyFocused = null;
  };

  const isActiveFn = options.isActive || (() => true);
  createRenderEffect(() => {
    const active = Boolean(typeof isActiveFn === 'function' ? isActiveFn() : isActiveFn);
    const container = resolveTarget(containerTarget);
    if (active && container) {
      if (activeContainer !== container) {
        deactivate(false);
        previouslyFocused = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        activeContainer = container;
        if (!activeContainer.hasAttribute('tabindex')) {
          activeContainer.setAttribute('tabindex', '-1');
        }
        activeContainer.addEventListener('keydown', onKeyDown);
        queueMicrotask(() => {
          if (!activeContainer) return;
          const initial = resolveTarget(options.initialFocus);
          if (initial && typeof initial.focus === 'function') {
            initial.focus();
            return;
          }
          const focusables = getFocusableElements(activeContainer);
          if (focusables.length > 0) {
            focusables[0].focus();
          } else {
            activeContainer.focus();
          }
        });
      }
    } else if (!active && activeContainer) {
      deactivate(true);
    }
  });

  onCleanup(() => deactivate(false));
  return () => deactivate(true);
}

// --- Roving Tabindex & Typeahead ---
/**
 * Wire arrow-key roving focus, Home/End navigation, and optional prefix typeahead.
 */
export function rovingFocus(containerTarget, itemsTarget, options = {}) {
  if (!BROWSER) return () => {};
  const orientation = options.orientation || 'both';
  const loop = options.loop !== false;
  const activateOnFocus = Boolean(options.activateOnFocus);
  let typeaheadQuery = '';
  let typeaheadTimer = null;

  const isDisabledItem = (el) =>
    el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true';

  const syncTabIndexes = (items, activeIdx) => {
    for (let i = 0; i < items.length; i++) {
      items[i].setAttribute('tabindex', i === activeIdx ? '0' : '-1');
    }
  };

  const moveFocusTo = (items, nextIdx) => {
    if (nextIdx < 0 || nextIdx >= items.length) return;
    syncTabIndexes(items, nextIdx);
    items[nextIdx].focus();
    if (activateOnFocus) {
      options.onActivate?.(items[nextIdx], nextIdx);
    }
  };

  const findNextEnabled = (items, startIdx, step) => {
    const len = items.length;
    if (len === 0) return -1;
    let idx = startIdx;
    for (let tries = 0; tries < len; tries++) {
      idx += step;
      if (loop) {
        idx = (idx + len) % len;
      } else if (idx < 0 || idx >= len) {
        return -1;
      }
      if (!isDisabledItem(items[idx])) return idx;
    }
    return -1;
  };

  const onKeyDown = (event) => {
    const container = resolveTarget(containerTarget);
    const items = resolveTargetList(itemsTarget);
    if (!container || items.length === 0) return;

    const currentIdx = items.indexOf(document.activeElement);
    const isRtl =
      typeof window !== 'undefined' &&
      window.getComputedStyle &&
      window.getComputedStyle(container).direction === 'rtl';

    const prevHoriz = isRtl ? 'ArrowRight' : 'ArrowLeft';
    const nextHoriz = isRtl ? 'ArrowLeft' : 'ArrowRight';
    let targetIdx = -1;

    if (
      (orientation === 'horizontal' || orientation === 'both') &&
      event.key === nextHoriz
    ) {
      targetIdx = findNextEnabled(items, currentIdx < 0 ? -1 : currentIdx, 1);
    } else if (
      (orientation === 'horizontal' || orientation === 'both') &&
      event.key === prevHoriz
    ) {
      targetIdx = findNextEnabled(items, currentIdx < 0 ? items.length : currentIdx, -1);
    } else if (
      (orientation === 'vertical' || orientation === 'both') &&
      event.key === 'ArrowDown'
    ) {
      targetIdx = findNextEnabled(items, currentIdx < 0 ? -1 : currentIdx, 1);
    } else if (
      (orientation === 'vertical' || orientation === 'both') &&
      event.key === 'ArrowUp'
    ) {
      targetIdx = findNextEnabled(items, currentIdx < 0 ? items.length : currentIdx, -1);
    } else if (event.key === 'Home') {
      targetIdx = findNextEnabled(items, -1, 1);
    } else if (event.key === 'End') {
      targetIdx = findNextEnabled(items, items.length, -1);
    } else if (
      options.typeahead !== false &&
      event.key.length === 1 &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey
    ) {
      typeaheadQuery += event.key.toLowerCase();
      if (typeaheadTimer) clearTimeout(typeaheadTimer);
      typeaheadTimer = setTimeout(() => {
        typeaheadQuery = '';
      }, 500);
      const start = currentIdx >= 0 ? (currentIdx + 1) % items.length : 0;
      for (let offset = 0; offset < items.length; offset++) {
        const idx = (start + offset) % items.length;
        const candidate = items[idx];
        if (isDisabledItem(candidate)) continue;
        const label = (candidate.textContent || '').trim().toLowerCase();
        if (label.startsWith(typeaheadQuery)) {
          event.preventDefault();
          moveFocusTo(items, idx);
          return;
        }
      }
      return;
    }

    if (targetIdx !== -1) {
      event.preventDefault();
      moveFocusTo(items, targetIdx);
    }
  };

  let attachedContainer = null;
  const attach = () => {
    const container = resolveTarget(containerTarget);
    const items = resolveTargetList(itemsTarget);
    if (items.length > 0) {
      const preferred = typeof options.activeIndex === 'function' ? options.activeIndex() : 0;
      const safeIdx = preferred >= 0 && preferred < items.length ? preferred : 0;
      syncTabIndexes(items, safeIdx);
    }
    if (container && attachedContainer !== container) {
      if (attachedContainer) attachedContainer.removeEventListener('keydown', onKeyDown);
      container.addEventListener('keydown', onKeyDown);
      attachedContainer = container;
    }
  };

  createRenderEffect(attach);

  const cleanup = () => {
    if (attachedContainer) {
      attachedContainer.removeEventListener('keydown', onKeyDown);
      attachedContainer = null;
    }
    if (typeaheadTimer) {
      clearTimeout(typeaheadTimer);
      typeaheadTimer = null;
    }
  };
  onCleanup(cleanup);
  return cleanup;
}

// --- Shared Live-Region Announcer ---
const liveRegions = { polite: null, assertive: null };

function getLiveRegion(politeness) {
  if (!BROWSER) return null;
  const mode = politeness === 'assertive' ? 'assertive' : 'polite';
  if (liveRegions[mode] && liveRegions[mode].isConnected) {
    return liveRegions[mode];
  }
  const existing = document.getElementById(`erm-live-${mode}`);
  if (existing) {
    liveRegions[mode] = existing;
    return existing;
  }
  const node = document.createElement('div');
  node.id = `erm-live-${mode}`;
  node.setAttribute('aria-live', mode);
  node.setAttribute('aria-atomic', 'true');
  node.style.cssText =
    'position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0;';
  document.body.appendChild(node);
  liveRegions[mode] = node;
  return node;
}

/**
 * Announce a message to assistive technology via a shared aria-live region.
 */
export function announce(message, politeness = 'polite') {
  if (!BROWSER || message == null) return;
  const region = getLiveRegion(politeness);
  if (!region) return;
  const text = String(message);
  region.textContent = '';
  queueMicrotask(() => {
    if (region.isConnected) {
      region.textContent = text;
    }
  });
}

// --- Built-In WAI-ARIA Widget Binders ---
/**
 * Wire WAI-ARIA dialog semantics, focus trap, Escape/outside dismiss, and trigger focus recovery.
 */
export function bindDialog(config) {
  if (!BROWSER || !config) return () => {};
  const isOpen = typeof config.isOpen === 'function' ? config.isOpen : () => Boolean(config.isOpen);
  const close = () => config.onClose?.();

  spreadAttrs(config.trigger, () => ({
    'aria-haspopup': 'dialog',
    'aria-expanded': Boolean(isOpen()),
    'aria-controls': resolveTarget(config.panel)?.id || undefined,
  }));

  spreadAttrs(config.panel, () => ({
    role: 'dialog',
    'aria-modal': 'true',
    'aria-labelledby': resolveTarget(config.title)?.id || undefined,
    'aria-describedby': resolveTarget(config.description)?.id || undefined,
    hidden: config.backdrop ? false : !isOpen(),
  }));

  if (config.backdrop) {
    spreadAttrs(config.backdrop, () => ({
      hidden: !isOpen(),
    }));
  }

  const stopTrap = trapFocus(config.panel, {
    isActive: isOpen,
    initialFocus: config.initialFocus,
    returnFocus: config.trigger,
  });

  const stopLayer = registerLayer({
    node: config.panel,
    ignore: config.trigger,
    isOpen,
    closeOnEscape: config.closeOnEscape !== false,
    closeOnOutside: config.closeOnOutside !== false,
    onDismiss: close,
  });

  return () => {
    stopTrap();
    stopLayer();
  };
}

/**
 * Wire WAI-ARIA popover semantics, aria-expanded, hidden toggling, and dismissable layer behavior.
 */
export function bindPopover(config) {
  if (!BROWSER || !config) return () => {};
  const isOpen = typeof config.isOpen === 'function' ? config.isOpen : () => Boolean(config.isOpen);
  const close = (reason) => {
    config.onClose?.(reason);
    if (reason === 'escape') {
      const triggerEl = resolveTarget(config.trigger);
      if (triggerEl && typeof triggerEl.focus === 'function') {
        queueMicrotask(() => triggerEl.focus());
      }
    }
  };

  spreadAttrs(config.trigger, () => ({
    'aria-haspopup': config.hasPopup || 'true',
    'aria-expanded': Boolean(isOpen()),
    'aria-controls': resolveTarget(config.panel)?.id || undefined,
  }));

  spreadAttrs(config.panel, () => ({
    hidden: !isOpen(),
  }));

  return registerLayer({
    node: config.panel,
    ignore: config.trigger,
    isOpen,
    closeOnEscape: config.closeOnEscape !== false,
    closeOnOutside: config.closeOnOutside !== false,
    onDismiss: close,
  });
}

/**
 * Wire WAI-ARIA tabs semantics (tablist, tab, tabpanel, aria-selected, roving keyboard focus).
 */
export function bindTabs(config) {
  if (!BROWSER || !config) return () => {};
  const getActive =
    typeof config.activeValue === 'function'
      ? config.activeValue
      : () => config.activeValue;
  const orientation = config.orientation || 'horizontal';

  spreadAttrs(config.list, () => ({
    role: 'tablist',
    'aria-orientation': orientation,
  }));

  createRenderEffect(() => {
    const activeVal = getActive();
    const tabs = resolveTargetList(config.tabs);
    const panels = resolveTargetList(config.panels);

    for (let i = 0; i < tabs.length; i++) {
      const tab = tabs[i];
      const val = tab.getAttribute('data-value') ?? String(i);
      const selected = val === String(activeVal);
      const panel = panels[i];
      tab.setAttribute('role', 'tab');
      tab.setAttribute('aria-selected', selected ? 'true' : 'false');
      tab.setAttribute('tabindex', selected ? '0' : '-1');
      if (panel?.id) tab.setAttribute('aria-controls', panel.id);
      if (panel) {
        panel.setAttribute('role', 'tabpanel');
        if (tab.id) panel.setAttribute('aria-labelledby', tab.id);
        if (selected) panel.removeAttribute('hidden');
        else panel.setAttribute('hidden', '');
      }
    }
  });

  return rovingFocus(config.list, config.tabs, {
    orientation,
    loop: config.loop !== false,
    activateOnFocus: config.activateOnFocus !== false,
    activeIndex: () => {
      const activeVal = String(getActive());
      const tabs = resolveTargetList(config.tabs);
      const idx = tabs.findIndex(
        (t, i) => (t.getAttribute('data-value') ?? String(i)) === activeVal
      );
      return idx >= 0 ? idx : 0;
    },
    onActivate: (tab, idx) => {
      const val = tab.getAttribute('data-value') ?? String(idx);
      config.onChange?.(val);
    },
  });
}

/**
 * Wire WAI-ARIA accordion triggers and regions with keyboard arrow navigation.
 */
export function bindAccordion(config) {
  if (!BROWSER || !config) return () => {};
  const isItemOpen =
    typeof config.isOpenItem === 'function'
      ? config.isOpenItem
      : () => false;

  createRenderEffect(() => {
    const triggers = resolveTargetList(config.triggers);
    const panels = resolveTargetList(config.panels);
    for (let i = 0; i < triggers.length; i++) {
      const trig = triggers[i];
      const panel = panels[i];
      const val = trig.getAttribute('data-value') ?? String(i);
      const open = Boolean(isItemOpen(val, i));
      trig.setAttribute('aria-expanded', open ? 'true' : 'false');
      if (panel?.id) trig.setAttribute('aria-controls', panel.id);
      if (panel) {
        panel.setAttribute('role', 'region');
        if (trig.id) panel.setAttribute('aria-labelledby', trig.id);
        if (open) panel.removeAttribute('hidden');
        else panel.setAttribute('hidden', '');
      }
    }
  });

  return rovingFocus(config.root || config.triggers, config.triggers, {
    orientation: 'vertical',
    loop: config.loop !== false,
    typeahead: false,
  });
}

/**
 * Wire WAI-ARIA menu semantics, keyboard open/traversal, typeahead, and outside/Escape dismiss.
 */
export function bindMenu(config) {
  if (!BROWSER || !config) return () => {};
  const isOpen = typeof config.isOpen === 'function' ? config.isOpen : () => Boolean(config.isOpen);

  spreadAttrs(config.trigger, () => ({
    'aria-haspopup': 'menu',
    'aria-expanded': Boolean(isOpen()),
    'aria-controls': resolveTarget(config.list)?.id || undefined,
    onKeyDown: (event) => {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp' || event.key === 'Enter' || event.key === ' ') {
        if (!isOpen()) {
          event.preventDefault();
          config.onOpen?.(event.key === 'ArrowUp' ? 'last' : 'first');
        }
      }
    },
  }));

  spreadAttrs(config.list, () => ({
    role: 'menu',
    hidden: !isOpen(),
  }));

  createRenderEffect(() => {
    const open = Boolean(isOpen());
    const items = resolveTargetList(config.items);
    for (let i = 0; i < items.length; i++) {
      items[i].setAttribute('role', 'menuitem');
    }
    if (open && items.length > 0) {
      queueMicrotask(() => {
        const firstEnabled = items.find(
          (el) => !el.hasAttribute('disabled') && el.getAttribute('aria-disabled') !== 'true'
        );
        firstEnabled?.focus();
      });
    }
  });

  const stopRoving = rovingFocus(config.list, config.items, {
    orientation: 'vertical',
    loop: true,
    typeahead: true,
  });

  const stopLayer = registerLayer({
    node: config.list,
    ignore: config.trigger,
    isOpen,
    onDismiss: (reason) => {
      config.onClose?.(reason);
      if (reason === 'escape') {
        const trig = resolveTarget(config.trigger);
        if (trig && typeof trig.focus === 'function') queueMicrotask(() => trig.focus());
      }
    },
  });

  return () => {
    stopRoving();
    stopLayer();
  };
}

/**
 * Wire WAI-ARIA combobox/select listbox semantics, active descendant, typeahead, and announcements.
 */
export function bindSelect(config) {
  if (!BROWSER || !config) return () => {};
  const isOpen = typeof config.isOpen === 'function' ? config.isOpen : () => Boolean(config.isOpen);
  const getValue = typeof config.value === 'function' ? config.value : () => config.value;

  spreadAttrs(config.trigger, () => ({
    role: 'combobox',
    'aria-haspopup': 'listbox',
    'aria-expanded': Boolean(isOpen()),
    'aria-controls': resolveTarget(config.list)?.id || undefined,
    'aria-labelledby': resolveTarget(config.label)?.id || undefined,
  }));

  spreadAttrs(config.list, () => ({
    role: 'listbox',
    hidden: !isOpen(),
  }));

  createRenderEffect(() => {
    const open = Boolean(isOpen());
    const current = getValue();
    const opts = resolveTargetList(config.options);
    let selectedEl = null;

    for (let i = 0; i < opts.length; i++) {
      const opt = opts[i];
      const optVal = opt.getAttribute('data-value') ?? opt.textContent?.trim() ?? String(i);
      const selected = current !== undefined && current !== null && optVal === String(current);
      opt.setAttribute('role', 'option');
      opt.setAttribute('aria-selected', selected ? 'true' : 'false');
      if (selected) selectedEl = opt;
    }

    const trig = resolveTarget(config.trigger);
    if (trig) {
      if (open && selectedEl?.id) trig.setAttribute('aria-activedescendant', selectedEl.id);
      else trig.removeAttribute('aria-activedescendant');
    }

    if (open && opts.length > 0) {
      queueMicrotask(() => {
        (selectedEl || opts[0])?.focus();
      });
    }
  });

  const stopRoving = rovingFocus(config.list, config.options, {
    orientation: 'vertical',
    loop: true,
    typeahead: true,
  });

  const stopLayer = registerLayer({
    node: config.list,
    ignore: config.trigger,
    isOpen,
    onDismiss: (reason) => {
      config.onClose?.(reason);
      if (reason === 'escape') {
        const trig = resolveTarget(config.trigger);
        if (trig && typeof trig.focus === 'function') queueMicrotask(() => trig.focus());
      }
    },
  });

  return () => {
    stopRoving();
    stopLayer();
  };
}
