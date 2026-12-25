// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Reactive decorators for WebUIElement properties.
 *
 * Uses TypeScript's `experimentalDecorators` emit, matching the FAST ecosystem
 * conventions. This module holds both the reactive metadata registries (the
 * read side that {@link WebUIElement} consults to route `setState`/SSR seeding)
 * and the `@observable`/`@attr` decorators (the write side that populates them).
 *
 * Note on bundling: esbuild — the bundler every WebUI app and example uses —
 * performs function-level dead-code elimination, so an HTML-only app that never
 * references `@observable`/`@attr` already tree-shakes the write side away while
 * keeping only the read helpers the engine imports. Splitting this module would
 * add files without removing a single shipped byte, so it deliberately stays
 * one unit.
 */

import { invokeRenderCallback } from './render-completion-contract.js';
import { REQUEST_UPDATE } from './render-scheduler.js';
import { kebabCase } from './attribute-name.js';

// ---------------------------------------------------------------------------
// kebab-case attribute naming
// ---------------------------------------------------------------------------

/**
 * Convert a camelCase DOM property name into its kebab-case HTML attribute form.
 *
 * ARIA attributes (`ariaXxxYyy → aria-` + lowercase remainder) are handled
 * algorithmically. Irregular HTML names use their lowercase spelling without
 * allocating a module-owned property dictionary and duplicate value strings.
 */
export function toKebabCase(str: string): string {
  switch (str) {
    case 'accessKey':
    case 'autoCapitalize':
    case 'contentEditable':
    case 'crossOrigin':
    case 'dirName':
    case 'fetchPriority':
    case 'formAction':
    case 'formEnctype':
    case 'formMethod':
    case 'formNoValidate':
    case 'formTarget':
    case 'inputMode':
    case 'isMap':
    case 'maxLength':
    case 'minLength':
    case 'noModule':
    case 'noValidate':
    case 'readOnly':
    case 'referrerPolicy':
    case 'tabIndex':
    case 'useMap':
      return str.toLowerCase();
  }
  // ARIA properties: ariaXxxYyy → aria- + lowercase remainder
  if (str.length > 4 && str.charCodeAt(0) === 97 /* a */ && str.startsWith('aria') && str.charCodeAt(4) >= 65 && str.charCodeAt(4) <= 90) {
    return 'aria-' + str.slice(4).toLowerCase();
  }
  return kebabCase(str, 0);
}

// ---------------------------------------------------------------------------
// Reactive metadata registries (read side)
// ---------------------------------------------------------------------------

type ReactiveInstance = Record<string | symbol, unknown>;

interface AttrDefinition {
  /** Reflected HTML attribute name. */
  a: string;
  /** Component property name. */
  p: string;
  /** Boolean attribute mode. */
  b: boolean;
}

/** Marks the active reflection `(attribute, value)` token so the reverse
 *  attributeChangedCallback path suppresses only our own synchronous echo,
 *  without swallowing nested external `setAttribute` writes during re-entrant
 *  `$flush()` callbacks. */
const reflectingAttribute = Symbol();
/** Tracks captured `$pu` keys superseded by an explicit detached post-upgrade write. */
const detachedWritten = Symbol();
type CapturedPreUpgrade = Record<string, unknown> & { [detachedWritten]?: Set<string> };

const EMPTY_SET = new Set<string>();

function parentConstructor(ctor: Function): Function | null {
  const parent = Object.getPrototypeOf(ctor);
  return typeof parent === 'function' && parent !== Function.prototype ? parent : null;
}

/** Walk a constructor prototype chain once and memoize the result on the leaf constructor. */
function lookupRegistry<T>(
  registry: WeakMap<Function, T | null>,
  ctor: Function | null,
): T | undefined {
  let cur = ctor;
  let entry: T | null | undefined;
  while (cur && (entry = registry.get(cur)) === undefined) cur = parentConstructor(cur);
  if (ctor && cur !== ctor) registry.set(ctor, entry ?? null);
  return entry ?? undefined;
}

/** Per-class registry of @observable property names. */
const observableRegistry = new WeakMap<Function, Set<string> | null>();

/** Get the set of @observable property names registered for a class. */
export function getObservableNames(ctor: Function): Set<string> {
  return lookupRegistry(observableRegistry, ctor) ?? EMPTY_SET;
}

function registerObservableProperty(ctor: Function, name: string): void {
  let names = observableRegistry.get(ctor);
  const inherited = lookupRegistry(observableRegistry, parentConstructor(ctor));
  if (!names || names === inherited) {
    names = new Set(inherited);
    observableRegistry.set(ctor, names);
  }
  names.add(name);
}

/** Registry of attribute-name → property-name mappings per constructor.
 *  Used by `attributeChangedCallback` to route attribute changes to properties. */
const attrByAttribute = new WeakMap<Function, Map<string, AttrDefinition> | null>();

/** Registry of property-name → attribute metadata, used for mount-time sync. */
const attrByProperty = new WeakMap<Function, Map<string, AttrDefinition> | null>();

function setAttrEntry(
  registry: WeakMap<Function, Map<string, AttrDefinition> | null>,
  ctor: Function,
  key: string,
  definition: AttrDefinition,
): void {
  let map = registry.get(ctor);
  const inherited = lookupRegistry(registry, parentConstructor(ctor));
  if (!map || map === inherited) {
    map = new Map(inherited);
    registry.set(ctor, map);
  }
  map.set(key, definition);
}

export function isAttributeProperty(ctor: Function, property: string): boolean {
  return lookupRegistry(attrByProperty, ctor)?.has(property) === true;
}

/** Return the reflected HTML attribute name for an `@attr` property. */
export function attributeNameForProperty(
  ctor: Function,
  property: string,
): string | undefined {
  return lookupRegistry(attrByProperty, ctor)?.get(property)?.a;
}

// ---------------------------------------------------------------------------
// Attribute reflection
// ---------------------------------------------------------------------------

function reflectPropertyToAttribute(
  instance: ReactiveInstance,
  definition: AttrDefinition,
  value: unknown,
): void {
  const element = instance as unknown as HTMLElement;
  const attrName = definition.a;
  const attrValue = definition.b
    ? (value ? '' : null)
    : value == null ? null : String(value);
  if (definition.b ? element.hasAttribute(attrName) === !!value : element.getAttribute(attrName) === attrValue) return;
  const token = instance[reflectingAttribute] = attrValue === null ? attrName : `${attrName}=${attrValue}`;
  try {
    if (attrValue === null) element.removeAttribute(attrName);
    else element.setAttribute(attrName, attrValue);
  } finally {
    if (instance[reflectingAttribute] === token) instance[reflectingAttribute] = undefined;
  }
}

/** Reflect every @attr property of an instance to its attribute at mount. */
export function syncAttrProperties(instance: object, ctor: Function): void {
  const attrs = lookupRegistry(attrByProperty, ctor);
  if (!attrs) return;

  const reactiveInstance = instance as ReactiveInstance;
  for (const definition of attrs.values()) {
    reflectPropertyToAttribute(
      reactiveInstance,
      definition,
      reactiveInstance[definition.p],
    );
  }
}

// ---------------------------------------------------------------------------
// Decorators (write side)
// ---------------------------------------------------------------------------

/**
 * Shared logic for installing a reactive getter/setter on a class prototype.
 * The backing value is stored in a private `_prop` field on the instance.
 */
function createReactiveProperty(
  proto: Record<string, unknown>,
  name: string,
  attrDefinition?: AttrDefinition,
): void {
  const backingKey = `_${name}`;
  const changedKey = `${name}Changed`;

  Object.defineProperty(proto, name, {
    get(this: ReactiveInstance) {
      return this[backingKey];
    },
    set(this: ReactiveInstance, newValue: unknown) {
      const captured = this['$pu'] as CapturedPreUpgrade | undefined;
      // :defined stays false during an upgrade's constructor and field initializers.
      if (captured && name in captured && (this as unknown as HTMLElement).matches(':defined')) {
        if ((this as unknown as HTMLElement).isConnected) {
          delete captured[name];
          if (!Object.keys(captured).length) this['$pu'] = undefined;
        } else {
          captured[name] = newValue;
          (captured[detachedWritten] ??= new Set()).add(name);
        }
      }
      const oldValue = this[backingKey];
      if (Object.is(oldValue, newValue)) {
        if (this['$deferredSSR'] === true) {
          (this[REQUEST_UPDATE] as ((path?: string) => void) | undefined)?.call(this, name);
        }
        return;
      }
      this[backingKey] = newValue;

      if (this['$ready'] === true || (this as unknown as HTMLElement).isConnected) {
        (this[REQUEST_UPDATE] as ((path?: string) => void) | undefined)?.call(this, name);
      }

      if (attrDefinition) {
        if ((this['$ce'] as (() => boolean) | undefined)?.()) {
          reflectPropertyToAttribute(this, attrDefinition, newValue);
        } else if (this['$hydrated']) {
          this['$dq'] = (this['$dq'] as number) | 4;
        }
      }

      const callback = this[changedKey];
      if (typeof callback === 'function') {
        const record = this['$rc'];
        if (typeof record === 'function') {
          (record as (name: string, old: unknown) => void).call(this, name, oldValue);
        } else {
          invokeRenderCallback(
            this as unknown as HTMLElement,
            callback as (old: unknown, next: unknown) => void,
            oldValue,
            newValue,
          );
        }
      }
    },
    enumerable: true,
    configurable: true,
  });
}

/**
 * Marks a property as observable. Changes update targeted bindings and invoke
 * `nameChanged(oldValue, newValue)` after the component is mounted.
 */
export function observable(target: object, name: string): void {
  const ctor = (target as Record<string, unknown>).constructor as Function;
  registerObservableProperty(ctor, name);
  createReactiveProperty(target as Record<string, unknown>, name);
}

/**
 * Like {@link observable} but also reflects to/from an HTML attribute
 * (kebab-case). The decorator patches `observedAttributes` and
 * `attributeChangedCallback` on the class so changes flow in both directions.
 *
 * @example
 * ```ts
 * class MyEl extends WebUIElement {
 *   @attr myProp = 'default';
 *   // syncs with attribute "my-prop"
 * }
 * ```
 */
export interface AttrOptions {
  attribute?: string;
  /** When `'boolean'`, the property is `true` when the attribute is present
   *  and `false` when absent — matching native HTML boolean attribute semantics.
   *  Default is string mode (property receives the attribute string value). */
  mode?: 'boolean';
}

function applyAttr(
  target: object,
  name: string,
  options?: AttrOptions,
): void {
  const proto = target as Record<string, unknown>;
  const ctor = proto.constructor as typeof HTMLElement & {
    _observedAttrs?: string[];
  };
  const attrName = options?.attribute ?? toKebabCase(name);
  const definition: AttrDefinition = {
    a: attrName,
    p: name,
    b: options?.mode === 'boolean',
  };

  // 1. Install the reactive getter/setter (same as @observable), with
  // attribute reflection enabled after the element finishes hydration.
  registerObservableProperty(ctor, name);
  createReactiveProperty(proto, name, definition);

  // 2. Register the attribute mapping.
  setAttrEntry(attrByAttribute, ctor, attrName, definition);
  setAttrEntry(attrByProperty, ctor, name, definition);

  // 3. Accumulate observed attributes on the constructor.
  if (!Object.hasOwn(ctor, '_observedAttrs')) {
    const observed = ctor._observedAttrs = ctor._observedAttrs ? ctor._observedAttrs.slice() : [];

    // Define the static getter that `customElements.define` inspects.
    Object.defineProperty(ctor, 'observedAttributes', {
      get: () => observed,
      configurable: true,
    });

    // Patch `attributeChangedCallback` once per class.
    const origACB = proto['attributeChangedCallback'] as
      | ((name: string, oldVal: string | null, newVal: string | null) => void)
      | undefined;

    proto['attributeChangedCallback'] = function (
      this: Record<string, unknown>,
      attribute: string,
      oldVal: string | null,
      newVal: string | null,
    ) {
      // Route the attribute change to the corresponding property.
      const definition = lookupRegistry(attrByAttribute, this.constructor as Function)?.get(attribute);
      if (
        definition &&
        (this as unknown as Element).getAttribute(attribute) === newVal &&
        (this as ReactiveInstance)[reflectingAttribute] !== (newVal === null ? attribute : `${attribute}=${newVal}`)
      ) {
        (this as ReactiveInstance)[reflectingAttribute] = undefined;
        // Initial attribute reactions must not replace pre-upgrade own properties.
        const p = definition.p;
        const captured = this['$pu'] as CapturedPreUpgrade | undefined;
        if (captured) this['$pu'] = undefined;
        try {
          const val = definition.b ? newVal !== null : newVal;
          this[p] = val;
          if (captured && p in captured && (oldVal !== null || captured[detachedWritten]?.has(p))) {
            captured[p] = val;
          }
        } finally {
          if (captured) this['$pu'] = captured;
        }
      }

      // Preserve any pre-existing attributeChangedCallback.
      origACB?.call(this, attribute, oldVal, newVal);
    };
  }

  ctor._observedAttrs!.push(attrName);
}

export function attr(target: object, name: string): void;
export function attr(options: AttrOptions): (target: object, name: string) => void;
export function attr(
  targetOrOptions: object | AttrOptions,
  name?: string,
): void | ((target: object, name: string) => void) {
  if (typeof name === 'string') {
    applyAttr(targetOrOptions as object, name);
    return;
  }

  const options = targetOrOptions as AttrOptions;
  return (target: object, propName: string): void => {
    applyAttr(target, propName, options);
  };
}
