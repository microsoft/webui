// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Pre-hydration form-control preservation helpers.
 *
 * Only invoked for SSR components flagged at build time with `TemplateMeta.fc === 1`
 * (or `WebUIFormElement` subclasses), and dead-code-eliminated entirely when
 * `__WEBUI_FEATURES__` omits `FEATURE_FORMS` (bit 5).
 */

export type FormHydrationState =
  | HTMLElement
  | null
  | readonly [
      prevHost: HTMLElement | null,
      control: HTMLInputElement | HTMLTextAreaElement,
      start: number,
      end: number,
      dir: 'forward' | 'backward' | 'none' | null,
    ];

let preservingHost: HTMLElement | null = null;
let editCache: Map<Element, boolean> | undefined;

function isTextControl(el: Element): boolean {
  return el.localName === 'input' || el.localName === 'textarea';
}

function isOptionDisabled(opt: HTMLOptionElement, select: HTMLSelectElement): boolean {
  for (let n: Element | null = opt; n && n !== select; n = n.parentElement) {
    if ((n === opt || n.localName === 'optgroup') && (n as HTMLOptionElement).disabled) return true;
  }
  return false;
}

function activeControlInRoot(root: ShadowRoot | HTMLElement, host: HTMLElement): Element | null {
  const scope = root !== host ? root : host.getRootNode?.();
  const el = (scope && 'activeElement' in scope ? scope as Document : host.ownerDocument)?.activeElement;
  return el && (root !== host || host.contains?.(el)) ? el : null;
}

/**
 * Begin pre-hydration form preservation for one SSR component mount.
 *
 * Zero-allocation when no text-selectable control inside `root` is focused.
 */
export function enterFormHydration(
  root: ShadowRoot | HTMLElement,
  host: HTMLElement,
  guardEdits: boolean,
): FormHydrationState {
  const prev = preservingHost;
  if (guardEdits) preservingHost = host;
  const el = activeControlInRoot(root, host) as HTMLInputElement | null;
  if (el && isTextControl(el)) {
    try {
      const s = el.selectionStart;
      const e = el.selectionEnd;
      if (s !== null && e !== null && 'setSelectionRange' in el) {
        return [prev, el, s, e, el.selectionDirection];
      }
    } catch { /* non-selectable input types (checkbox, email, number, etc.) */ }
  }
  return prev;
}

/** Unwind form preservation state and restore focus/selection if hydration disturbed it. */
export function leaveFormHydration(
  root: ShadowRoot | HTMLElement,
  host: HTMLElement,
  state: FormHydrationState,
  restore?: boolean,
): void {
  const arr = Array.isArray(state);
  const prev = arr ? state[0] : (state as HTMLElement | null);
  preservingHost = prev;
  if (!prev) editCache = undefined;
  if (!arr || !restore) return;
  const [, c, s, e, d] = state;
  if (c.isConnected) {
    try {
      if (activeControlInRoot(root, host) !== c) c.focus?.({ preventScroll: true });
      if (c.selectionStart !== s || c.selectionEnd !== e || (d && c.selectionDirection !== d)) {
        c.setSelectionRange(s, e, d || undefined);
      }
    } catch { /* control became non-selectable during hydration */ }
  }
}

/**
 * Return true when `host` is currently performing initial SSR hydration and
 * `el` already carries a native user edit that must not be overwritten.
 */
export function shouldPreserveFormEdit(
  host: HTMLElement,
  el: Element,
  name: string,
): boolean {
  return preservingHost === host && isUserEditedControl(el, name);
}

/**
 * Return true when a native form control already carries a user edit that
 * differs from its SSR HTML default.
 *
 * Inside an active hydration scope, per-radio-group and per-select edited
 * status is snapshotted once before the first write to that group/select so
 * clearing an untouched SSR default before applying the next option never
 * misclassifies the follow-up write as a user edit.
 */
export function isUserEditedControl(el: Element, name: string): boolean {
  const tag = el.localName;
  if (name === 'value' && isTextControl(el)) {
    return (el as HTMLInputElement).value !== (el as HTMLInputElement).defaultValue;
  }
  if (tag === 'input' && name === 'checked') {
    const inp = el as HTMLInputElement;
    if (inp.type !== 'radio' || !inp.name) return inp.checked !== inp.defaultChecked;
    const hit = editCache?.get(inp);
    if (hit !== undefined) return hit;
    let edited = inp.checked !== inp.defaultChecked;
    const form = inp.form;
    const list = form
      ? form.elements
      : (inp.getRootNode?.() as ParentNode | undefined)?.querySelectorAll?.('input[type=radio]');
    const group: HTMLInputElement[] = [inp];
    if (list) {
      for (const ri of list as unknown as Iterable<HTMLInputElement>) {
        if (ri.localName === 'input' && ri.type === 'radio' && ri.name === inp.name && ri.form === form) {
          group.push(ri);
          edited ||= ri.checked !== ri.defaultChecked;
        }
      }
    }
    if (preservingHost) {
      const cache = (editCache ??= new Map());
      for (const ri of group) cache.set(ri, edited);
    }
    return edited;
  }
  if (tag === 'option' && name === 'selected') {
    const opt = el as HTMLOptionElement;
    const sel = opt.closest?.('select') as HTMLSelectElement | null | undefined;
    if (!sel || sel.multiple) return opt.selected !== opt.defaultSelected;
    const cached = editCache?.get(sel);
    if (cached !== undefined) return cached as boolean;
    let def: HTMLOptionElement | undefined;
    let cur: HTMLOptionElement | undefined;
    for (const o of sel.options) {
      if (o.defaultSelected || (!def && sel.size <= 1 && !isOptionDisabled(o, sel))) def = o;
      if (o.selected) cur = o;
    }
    const edited = cur !== def;
    if (preservingHost) (editCache ??= new Map()).set(sel, edited);
    return edited;
  }
  return false;
}
