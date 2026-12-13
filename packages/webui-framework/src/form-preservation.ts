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
 * Zero-allocation when no text-selectable control inside `root` is focused;
 * only allocates a 5-tuple when an `<input>` or `<textarea>` holds a live
 * selection range.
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
  if (!Array.isArray(state)) {
    preservingHost = state as HTMLElement | null;
    return;
  }
  const [prev, c, s, e, d] = state;
  preservingHost = prev;
  if (restore && c.isConnected) {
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
  next: unknown,
): boolean {
  return preservingHost === host && isUserEditedControl(el, name, next);
}

/**
 * Return true when a native form control already carries a user edit that
 * differs from its SSR HTML default.
 */
export function isUserEditedControl(el: Element, name: string, next: unknown): boolean {
  const tag = el.localName;
  if (name === 'value' && isTextControl(el)) {
    return (el as HTMLInputElement).value !== (el as HTMLInputElement).defaultValue;
  }
  if (tag === 'input' && name === 'checked') {
    const inp = el as HTMLInputElement;
    if (inp.checked !== inp.defaultChecked) return true;
    if (inp.type === 'radio' && next && inp.name) {
      const form = inp.form;
      const list = form
        ? form.elements
        : (inp.getRootNode?.() as ParentNode | undefined)?.querySelectorAll?.('input[type=radio]');
      if (list) {
        for (const ri of list as unknown as Iterable<HTMLInputElement>) {
          if (
            ri.localName === 'input' &&
            ri.type === 'radio' &&
            ri.name === inp.name &&
            ri.form === form &&
            ri.checked !== ri.defaultChecked
          ) return true;
        }
      }
    }
  }
  if (tag === 'option' && name === 'selected') {
    const opt = el as HTMLOptionElement;
    const sel = opt.closest?.('select') as HTMLSelectElement | null | undefined;
    if (!sel || sel.multiple) return opt.selected !== opt.defaultSelected;
    let def: HTMLOptionElement | undefined;
    let cur: HTMLOptionElement | undefined;
    for (const o of sel.options) {
      if (o.defaultSelected || (!def && sel.size <= 1 && !isOptionDisabled(o, sel))) def = o;
      if (o.selected) cur = o;
    }
    return cur !== def;
  }
  return false;
}
