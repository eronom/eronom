# ERM Reactive Framework (`libs/erm/`)

ERM (Eronom Reactive Modules) is the native full-stack template and component framework built directly into Eronom. It powers reactive single-file `.erm` components, scoped CSS styling, dynamic server-side rendering (SSR/SSG/PPR), and live WebSocket Hot Module Reloading (HMR).

---

## Architecture & Subsystems

```text
libs/erm/
├── compiler/           # Single-pass .erm template compiler
│   ├── blocks.rs       # Control blocks: {#if}, {#for}
│   ├── components.rs   # Slot forwarding, wrapperless SSR, static elision, @eds fallbacks
│   ├── css.rs          # Scoped CSS & compile-time useStyle class inlining
│   ├── eds.rs          # Eronom Design System tokens and utility primitives
│   ├── page.rs         # Layouts, routes, zero-JS static gating, conditional a11y import
│   ├── reactivity.rs   # Reactivity lowering: useState -> erm.get / erm.set / bindAttr
│   ├── template_js.rs  # Client-side micro-runtime injection
│   └── tree.rs         # Component AST tree processing
├── server/             # Full-stack HTTP & WebSocket server engine
│   ├── dev.rs          # Development server, file watcher, and HMR engine
│   ├── handler.rs      # HTTP request dispatching and static asset pipeline
│   ├── render.rs       # SSR, SSG, and PPR HTML rendering pipelines
│   ├── router.rs       # File-system-based and programmatic routing tree
│   ├── ffi.rs          # Native server FFI bindings
│   └── types.rs        # Server and request types
├── eval.rs             # Runtime template expression evaluator
├── router.rs           # Client/server route abstractions
└── mod.rs              # ERM module exports
```

---

## Key Capabilities

### 1. Template Compiler (`compiler/`)
- Compiles single-file `.erm` components into wrapperless SSR HTML markup, scoped CSS rules, and surgical client-side reactive state handlers.
- Inlines static `useStyle({ ... })` class references at compile time and strips unused style declarations from client bundles.
- Elides purely static components (including `@eds/Card.erm`, `@eds/Text.erm`, `@eds/Button.erm`, etc.) to pure HTML and scoped CSS with zero client JavaScript emitted when no reactive state or event handlers are used.
- Lowers state mutations (`count++`, `value = x`) and reactive ARIA/boolean attributes (`aria-expanded={open}`, `hidden={!open}`) into runtime primitives (`erm.init`, `erm.get`, `erm.set`, `erm.update`, `bindAttr`, `bindEvent`).
- Resolves built-in accessible UI components from embedded `libs/eds/components/*.erm` (`Dialog`, `Popover`, `Menu`, `Accordion`, `Tabs`, `Select`, `Card`, `Button`, etc.) while allowing user overrides in `components/` or `app/components/`.

### 2. Modular WAI-ARIA Primitives (`/modules/erm/a11y.js`)
- Ships accessibility helpers (`bindDialog`, `bindPopover`, `bindMenu`, `bindAccordion`, `bindTabs`, `bindSelect`, `trapFocus`, `rovingFocus`, `registerLayer`, `announce`) only on pages and production bundles that invoke interactive widget primitives.
- Provides coordinated Escape/outside-dismiss layer stacks, focus trapping and trigger restoration, RTL-aware roving focus, typeahead navigation, and live-region announcements.

### 3. Modular Browser IndexedDB Persistence (`/modules/erm/indexeddb.js`)
- Conditionally auto-imported only on `.erm` pages that reference IndexedDB helpers (`openDB`, `deleteDB`, `listDatabases`, `keyRange`, `useIndexedDB`, `useIndexedDBQuery`, `createIndexedDBStore`, `isIndexedDBSupported`, `idb`).
- Excludes client IndexedDB calls during SSR/PPR server lowering while preserving `defaultValue` / `initialValue` defaults for initial HTML rendering.
- Supports `eronom check` and `eronom transpile` client `.er` scripts via the virtual `"erm/indexeddb"` import specifier.

### 4. Multi-Mode Rendering Engine (`server/render.rs`)
- **SSR (Server-Side Rendering)**: Dynamically renders pages on incoming requests with live server data.
- **SSG (Static Site Generation)**: Pre-renders pages at build time into standalone static HTML and CSS.
- **PPR (Partial Prerendering)**: Emits static layout shells immediately and streams dynamic reactive blocks asynchronously.

### 4. Live WebSocket HMR (`server/dev.rs`)
- Embedded in the local development server (`eronom dev`).
- Watches `.erm` files for changes, re-compiles modified components, and pushes targeted DOM updates to the browser over an open WebSocket connection without full-page reloads.

---

## Testing

Run ERM compiler and rendering test suites:

```bash
cargo test erm
```
