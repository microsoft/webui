// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Hydration-mismatch diagnostic (issue #379).
 *
 * A reactive write that runs while an element is connected but before hydration
 * finishes — a `@observable` field initializer, the `constructor`, or code
 * before `super.connectedCallback()` — is dropped by the reactive update's
 * pre-ready guard: the backing field changes, but the server-rendered DOM is
 * trusted and left untouched. That leaves the element's own observable
 * disagreeing with its DOM — silently, and inconsistently with client-side
 * rendering.
 *
 * The framework does NOT reconcile trusted SSR content: patching the DOM would
 * only repair the post-hydration state while leaving the first server paint
 * wrong, and it would erode the SSR-trust invariant (#286). Instead
 * `TemplateElement` records the pre-ready write paths and, once hydrated, calls
 * into this module to report any that disagree with the DOM — the same
 * hydration-mismatch signal React, Vue, Svelte, and Solid emit.
 *
 * This module is intentionally free of element internals: the comparisons are
 * pure functions over binding objects plus a small resolver context, so they
 * unit-test in isolation (see `hydration-mismatch.test.ts`) and keep the core
 * `template-element.ts` focused on lifecycle wiring. The comparisons are
 * read-only — they never mutate the DOM.
 */

import type {
  CompiledAttrMeta,
  CompiledAttrPart,
  CompiledCondition,
  PathRef,
  PathSpec,
  TemplateMeta,
} from './template.js';
import { evaluateCondition } from './template-conditions.js';
import {
  ATTR_KIND_BOOLEAN,
  ATTR_KIND_COMPLEX,
  ATTR_KIND_PROP_STRING,
  ATTR_KIND_TEMPLATE,
  hasNativeLiveProperty,
  type RepeatBinding,
  type ScopeFrame,
  type TemplateInstance,
} from './element/types.js';

/**
 * The slice of `TemplateElement` the comparators need to evaluate a binding's
 * current (post-write) value. Supplied by the element so this module never
 * reaches into private state.
 */
export interface MismatchContext {
  /** Resolve a template-part list (`data-x="{{a}}-{{b}}"`) to its string value. */
  resolveParts: (
    parts: CompiledAttrPart[],
    paths: readonly PathSpec[] | undefined,
    scope?: ScopeFrame,
  ) => string;
  /** Resolve a single property path to its current value. */
  resolveValue: (path: PathSpec, scope?: ScopeFrame) => unknown;
  /** Owning component metadata supplying the root `p` path table. */
  ownerMeta?: TemplateMeta;
}

function evalMismatchCond(
  condition: CompiledCondition,
  scope: ScopeFrame | undefined,
  paths: readonly PathSpec[] | undefined,
  ctx: MismatchContext,
): boolean {
  return evaluateCondition(
    condition,
    (ref, s) => ctx.resolveValue(paths![ref], s as ScopeFrame | undefined),
    scope,
  );
}

/**
 * Entry point invoked by `TemplateElement` through a dynamic `import()`.
 *
 * Compares each recorded pre-ready write path against the SSR DOM and, if any
 * diverged, emits the hydration-mismatch warning once. Routing the element
 * through this function keeps every comparator and the message string in this
 * module, reached only via that dynamic import — so a production bundler drops
 * the whole module when `__WEBUI_DEV__` folds `DEV` to `false` (see
 * `template-element.ts`). The comparison is read-only; it never mutates the DOM.
 */
export function reportHydrationMismatch(
  tag: string,
  writes: ReadonlySet<string>,
  root: TemplateInstance,
  ctx: MismatchContext,
): void {
  const mismatched: string[] = [];
  for (const path of writes) {
    if (instanceDisagreesWithDom(root, path, ctx)) mismatched.push(path);
  }
  if (mismatched.length !== 0) warnHydrationMismatch(tag, mismatched);
}

/**
 * True when any binding reachable from `root` for `changedRoot` disagrees with
 * the SSR DOM. Stops at the first disagreement — the caller only needs to know
 * whether the observable diverged, not every binding that did.
 */
export function instanceDisagreesWithDom(
  root: TemplateInstance,
  changedRoot: string,
  ctx: MismatchContext,
): boolean {
  const stack: TemplateInstance[] = [root];
  while (stack.length > 0) {
    const instance = stack.pop()!;
    const meta = instance.meta;
    const paths = (instance.fragment ?? ctx.ownerMeta)?.p;
    const textLen = meta.tx?.length ?? 0;
    const attrLen = meta.a?.length ?? 0;
    const condLen = meta.c?.length ?? 0;
    const dp = meta.dp;
    if (!dp) {
      if (instance === root) continue;
      // Single-root, repeat-free `<if>` subtrees omit `dp`; mirror `updateRoot`'s
      // fallback by checking every binding on the reached child instance.
      for (let i = 0; i < textLen; i++) {
        if (textDiffersFromDom(instance, i, paths, ctx)) return true;
      }
      for (let i = 0; i < attrLen; i++) {
        const el = instance.targets[textLen + i] as Element | undefined;
        const attr = meta.a![i];
        if (el && attr && attrDiffersFromDom(el, attr, paths, instance.scope, ctx)) return true;
      }
      for (let ci = 0; ci < condLen; ci++) {
        if (ci < instance.conds.length) {
          const s = instance.conds[ci];
          const child = s && 'meta' in s ? s : undefined;
          if (condDiffersFromDom(meta.c![ci][0], child !== undefined, instance.scope, paths, ctx)) return true;
          if (child) stack.push(child);
        }
      }
      for (let ri = 0; ri < instance.repeats.length; ri++) {
        if (repeatDiffersFromDom(instance.repeats[ri], ctx)) return true;
      }
      continue;
    }
    if (!Object.hasOwn(dp, changedRoot)) continue;
    const entry = dp[changedRoot];
    const attrEnd = textLen + attrLen;
    const condEnd = attrEnd + condLen;
    const condDescEnd = condEnd + condLen;

    for (let i = 0; i < entry.length; i++) {
      const slot = entry[i];
      if (slot < 0) {
        const k = ~slot;
        if (k < condLen) {
          // Provisional empty SSR bodies remain Comment anchors until reconciled.
          const s = instance.conds[k];
          if (s && 'meta' in s) stack.push(s);
        } else {
          const children = instance.repeats[k - condLen]?.instances;
          if (children) for (let j = 0; j < children.length; j++) stack.push(children[j]);
        }
      } else if (slot < textLen) {
        if (textDiffersFromDom(instance, slot, paths, ctx)) return true;
      } else if (slot < attrEnd) {
        const el = instance.targets[slot] as Element | undefined;
        const attr = meta.a?.[slot - textLen];
        if (el && attr && attrDiffersFromDom(el, attr, paths, instance.scope, ctx)) return true;
      } else if (slot < condDescEnd) {
        const desc = slot >= condEnd;
        const ci = slot - (desc ? condEnd : attrEnd);
        const entry = meta.c?.[ci];
        if (entry && ci < instance.conds.length) {
          const s = instance.conds[ci];
          const child = s && 'meta' in s ? s : undefined;
          if (condDiffersFromDom(entry[0], child !== undefined, instance.scope, paths, ctx)) return true;
          if (desc && child) stack.push(child);
        }
      } else {
        const rep = instance.repeats[slot - condDescEnd];
        if (rep && repeatDiffersFromDom(rep, ctx)) return true;
      }
    }
  }
  return false;
}

/** Text binding: compare the resolved value against the rendered text. */
export function textDiffersFromDom(
  instance: TemplateInstance,
  index: number,
  paths: readonly PathSpec[] | undefined,
  ctx: MismatchContext,
): boolean {
  const entry = instance.meta.tx?.[index];
  const node = instance.targets[index] as CharacterData | undefined;
  // Raw `{{{expr}}}` bindings render via innerHTML, which the browser
  // re-serializes on read (quote style, entity/attribute normalization, void
  // elements), so a value that truly matches SSR can compare unequal. Skip
  // them rather than emit a false mismatch.
  if (!entry || !node || entry[2] === 1) return false;
  return node.data !== ctx.resolveParts(entry[1], paths, instance.scope);
}

/** Attribute binding: compare per kind, skipping cases SSR legitimately owns. */
export function attrDiffersFromDom(
  el: Element,
  entry: CompiledAttrMeta,
  paths: readonly PathSpec[] | undefined,
  scope: ScopeFrame | undefined,
  ctx: MismatchContext,
): boolean {
  const [name, kind, operand] = entry;
  switch (kind) {
    // Complex `:prop` bindings carry parent-delayed object data that a child
    // legitimately hydrates before the parent sets it — SSR is trusted (#286).
    case ATTR_KIND_COMPLEX:
      return false;
    case ATTR_KIND_BOOLEAN:
      return el.hasAttribute(name) !== evalMismatchCond(operand, scope, paths, ctx);
    case ATTR_KIND_TEMPLATE:
      return (el.getAttribute(name) ?? '') !== ctx.resolveParts(operand, paths, scope);
    default: {
      // Native live-property bindings and form-control properties can diverge
      // from SSR after user interaction or have no HTML attribute equivalent.
      if (kind >= ATTR_KIND_PROP_STRING) return false;
      if (
        (name === 'value' || name === 'checked' || name === 'selected')
        && hasNativeLiveProperty(el, name)
      ) return false;
      const v = ctx.resolveValue(paths![operand as PathRef], scope);
      return (el.getAttribute(name) ?? '') !== (v == null ? '' : String(v));
    }
  }
}

/**
 * Conditional binding: compare rendered PRESENCE, not the raw value. A pre-ready
 * write that changes the value but not the condition result (e.g. `count` 5→3
 * under `count > 0`) leaves the DOM correct and must not warn.
 */
export function condDiffersFromDom(
  condition: CompiledCondition,
  present: boolean,
  scope: ScopeFrame | undefined,
  paths: readonly PathSpec[] | undefined,
  ctx: MismatchContext,
): boolean {
  return present !== evalMismatchCond(condition, scope, paths, ctx);
}

/**
 * Repeat binding: compare the collection length against the rendered item
 * count. Length is an intentional proxy — a same-length content or order change
 * is not flagged, which keeps this cold-path check O(1) per repeat. Non-array
 * values coerce to length 0, mirroring the renderer (`element/diff.ts` and the
 * hydration path both treat non-arrays as empty), so the comparison stays
 * consistent with what was actually rendered.
 */
export function repeatDiffersFromDom(r: RepeatBinding, ctx: MismatchContext): boolean {
  const resolved = ctx.resolveValue(r.collection, r.scope);
  const expectedLength = Array.isArray(resolved) ? resolved.length : 0;
  return expectedLength !== r.instances.length;
}

/** Build the developer-facing warning text for a set of diverged observables. */
export function formatHydrationMismatch(tag: string, paths: string[]): string {
  const list = paths.map((p) => `"${p}"`).join(', ');
  return (
    `[WebUI] Hydration mismatch on <${tag}>: ` +
    `${list} changed at or before super.connectedCallback() to a value that ` +
    `differs from the server-rendered DOM. The DOM keeps the server value ` +
    `(SSR content is trusted), so the element's state and DOM disagree. ` +
    `Add the value to the SSR state, or assign it after super.connectedCallback().`
  );
}

/**
 * `(tag, path-set)` pairs already warned about in this document. Deduping on
 * the exact set of diverged paths — not just the tag — keeps a repeated
 * instance of the same bug quiet while still letting a genuinely different
 * later mismatch on the same component surface.
 */
const warnedMismatches = new Set<string>();

/** Emit the hydration-mismatch warning once per `(tag, diverged-path-set)`. */
export function warnHydrationMismatch(tag: string, paths: string[]): void {
  const key = `${tag}\u0000${[...paths].sort().join('\u0000')}`;
  if (warnedMismatches.has(key)) return;
  warnedMismatches.add(key);
  console.warn(formatHydrationMismatch(tag, paths));
}

/**
 * Clear the dedup cache. Test-only: warnings dedupe for the lifetime of the
 * document, so tests call this to assert warning behavior in isolation.
 */
export function resetHydrationMismatchWarnings(): void {
  warnedMismatches.clear();
}
