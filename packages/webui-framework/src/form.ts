// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * AOT Form-Associated Custom Element (FACE) base class (`@microsoft/webui-framework/aot-form.js`).
 *
 * Mirrors `@microsoft/webui-framework/form.js` on top of the thin AOT
 * `WebUIElement` runtime without bundling the interpreted `TemplateElement`.
 */

import { attr } from './decorators.js';
import { REQUEST_UPDATE } from './render-scheduler.js';
import { _fh } from './element/dom.js';
import { WebUIElement } from './element.js';
import type { AotFormHooks } from './element/aot-types.js';

/** Native form controls that can display a browser validation popup inside Shadow DOM. */
export type NativeValidationControl =
  | HTMLInputElement
  | HTMLTextAreaElement
  | HTMLSelectElement;

/** Either a concrete inner form control or a resolver for templates that remount or toggle it. */
export type NativeValidationTarget =
  | NativeValidationControl
  | (() => NativeValidationControl | null | undefined);

const VALIDITY_KEYS: readonly (keyof ValidityStateFlags)[] = [
  'valueMissing',
  'typeMismatch',
  'patternMismatch',
  'tooLong',
  'tooShort',
  'rangeUnderflow',
  'rangeOverflow',
  'stepMismatch',
  'badInput',
  'customError',
];

const FLAG_FORM_DISABLED = 1;
const FLAG_SYNCED_DISABLED = 2;
const FLAG_FORM_HYDRATED = 4;
const FLAG_SUPPRESS_INVALID = 8;
const FLAG_POPUP_QUEUED = 16;

const PROBE_FOCUS_EVENTS = ['blur', 'focusout', 'focus', 'focusin'] as const;
const SYNC_DISABLED = Symbol('webui.syncDisabled');

function extractValidityFlags(
  flags: ValidityStateFlags | undefined,
): ValidityStateFlags | undefined {
  if (!flags) return undefined;
  let out: ValidityStateFlags | undefined;
  for (let i = 0; i < VALIDITY_KEYS.length; i++) {
    const key = VALIDITY_KEYS[i];
    if (flags[key]) (out ??= {})[key] = true;
  }
  return out;
}

function isShadowIncludingDescendant(host: HTMLElement, candidate: Node): boolean {
  if (candidate === host) return false;
  if (host.shadowRoot?.contains(candidate) || host.contains(candidate)) return true;
  let root: Node | null = typeof candidate.getRootNode === 'function'
    ? candidate.getRootNode()
    : null;
  while (root && root !== host && 'host' in root) {
    const shadowHost = (root as ShadowRoot).host;
    if (!shadowHost || (shadowHost as Node) === root) return false;
    if (
      shadowHost === host ||
      host.shadowRoot?.contains(shadowHost) ||
      host.contains(shadowHost)
    ) {
      return true;
    }
    root = typeof shadowHost.getRootNode === 'function'
      ? shadowHost.getRootNode()
      : null;
  }
  return false;
}

/**
 * Opt-in AOT base class for Form-Associated Custom Elements (FACE).
 */
export class WebUIFormElement extends WebUIElement {
  static formAssociated = true;

  protected readonly internals: ElementInternals = this.attachInternals();

  /** Authored boolean `disabled` attribute/property. */
  disabled = false;

  #flags = 0;
  #customValidity = '';
  #validityFlags: ValidityStateFlags | undefined;
  #validityMessage: string | undefined;
  #validityAnchor: HTMLElement | undefined;
  #validationControl: NativeValidationControl | undefined;
  #validationSource: string | (() => NativeValidationControl | null | undefined) | undefined;
  #invalidListener: ((event: Event) => void) | undefined;
  #clearNativeValidity: (() => void) | undefined;
  #probeAnchor: HTMLElement | undefined;
  #clearProbe: ((restore: boolean) => void) | undefined;
  #probeTimer: ReturnType<typeof setTimeout> | undefined;
  #reportSeq = 0;

  protected override $fch(): AotFormHooks {
    return _fh;
  }

  get isDisabled(): boolean {
    return this.disabled || (this.#flags & FLAG_FORM_DISABLED) !== 0;
  }

  get form(): HTMLFormElement | null {
    return this.internals.form;
  }

  get labels(): NodeList {
    return this.internals.labels;
  }

  get validity(): ValidityState {
    return this.internals.validity;
  }

  get validationMessage(): string {
    return this.internals.validationMessage;
  }

  get willValidate(): boolean {
    return this.internals.willValidate;
  }

  checkValidity(): boolean {
    const prev = this.#flags & FLAG_SUPPRESS_INVALID;
    this.#flags |= FLAG_SUPPRESS_INVALID;
    try {
      return this.internals.checkValidity();
    } finally {
      if (!prev) this.#flags &= ~FLAG_SUPPRESS_INVALID;
    }
  }

  reportValidity(): boolean {
    const control = this.#currentValidationControl();
    return control ? this.$reportNativeValidity(control) : this.internals.reportValidity();
  }

  setCustomValidity(message: string): void {
    this.#customValidity = String(message);
    this.#applyValidity();
  }

  formDisabledCallback(disabled: boolean): void {
    if (disabled) this.#flags |= FLAG_FORM_DISABLED;
    else this.#flags &= ~FLAG_FORM_DISABLED;
    this.#applyValidity();
    if ((this.#flags & FLAG_FORM_HYDRATED) !== 0 && this.$ce()) {
      this.#applyFormDisabled();
    }
  }

  override connectedCallback(): void {
    super.connectedCallback();
    if (this.#currentValidationControl() && this.isConnected && !this.#invalidListener) {
      this.#attachInvalidListener();
    }
  }

  override disconnectedCallback(): void {
    this.#teardownValidation(false);
    super.disconnectedCallback();
  }

  override $destroy(): void {
    this.#teardownValidation(true);
    this.#flags &= ~FLAG_FORM_HYDRATED;
    this.#validityAnchor = undefined;
    super.$destroy();
  }

  protected override $ra(): boolean {
    if (!super.$ra()) return false;
    this.#flags |= FLAG_FORM_HYDRATED;
    this.#applyFormDisabled();
    if (this.#currentValidationControl() && this.isConnected && !this.#invalidListener) {
      this.#attachInvalidListener();
    }
    if (this.#customValidity !== '' || this.#validityFlags) {
      this.#applyValidity();
    }
    return true;
  }

  protected $syncFormDisabled(_disabled: boolean): void {}

  protected $validationAnchor(): HTMLElement | undefined {
    const anchor = this.#validityAnchor;
    if (anchor && isShadowIncludingDescendant(this, anchor)) return anchor;
    return this.#currentValidationControl();
  }

  protected $setFormValue(
    value: File | string | FormData | null,
    state?: File | string | FormData | null,
  ): void {
    if (this.isDisabled) {
      this.internals.setFormValue(null);
      return;
    }
    if (state === undefined) this.internals.setFormValue(value);
    else this.internals.setFormValue(value, state);
  }

  protected $setValidity(
    flags?: ValidityStateFlags,
    message?: string,
    anchor?: HTMLElement,
  ): void {
    const copied = extractValidityFlags(flags);
    const text = copied
      ? (message === undefined ? '' : String(message))
      : undefined;
    if (copied && text === '') {
      throw new TypeError(
        'WebUIFormElement.$setValidity() requires a non-empty message when any validity flag is true.',
      );
    }
    this.#validityFlags = copied;
    this.#validityMessage = text;
    if (anchor !== undefined) this.#validityAnchor = anchor;
    this.#applyValidity();
  }

  protected $setState(name: string, active: boolean): void {
    const states = this.internals.states;
    if (!states) return;
    if (active) states.add(name);
    else states.delete(name);
  }

  protected $delegateNativeValidation(
    target: NativeValidationTarget | null | undefined,
  ): void {
    if (target == null) {
      this.#teardownValidation(false);
      this.#validationControl = undefined;
      this.#validationSource = undefined;
      return;
    }
    let nextControl: NativeValidationControl | undefined;
    let nextSource: string | (() => NativeValidationControl | null | undefined) | undefined;
    if (typeof target === 'function') {
      nextSource = target;
      nextControl = target() ?? undefined;
    } else {
      nextControl = target;
      const keys = Object.keys(this);
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        const first = key.charCodeAt(0);
        if (
          first !== 36
          && first !== 95
          && (this as Record<string, unknown>)[key] === target
        ) {
          nextSource = key;
          break;
        }
      }
    }
    if (this.#validationControl === nextControl && this.#validationSource === nextSource) {
      if ((nextControl || nextSource) && this.isConnected && !this.#invalidListener) {
        this.#attachInvalidListener();
      }
      return;
    }
    this.#teardownValidation(false);
    this.#validationControl = nextControl;
    this.#validationSource = nextSource;
    if ((nextControl || nextSource) && this.isConnected) {
      this.#attachInvalidListener();
    }
  }

  protected $reportNativeValidity(
    control: NativeValidationControl | null | undefined = this.#currentValidationControl(),
  ): boolean {
    this.#clearProbe?.(true);
    const prev = this.#flags & FLAG_SUPPRESS_INVALID;
    this.#flags |= FLAG_SUPPRESS_INVALID;
    let invalidEvent: Event | undefined;
    const capture = (event: Event): void => {
      invalidEvent = event;
    };
    this.addEventListener('invalid', capture, true);
    let valid: boolean;
    try {
      valid = this.internals.reportValidity();
    } finally {
      this.removeEventListener('invalid', capture, true);
      if (!prev) this.#flags &= ~FLAG_SUPPRESS_INVALID;
    }
    if (!valid && control && !invalidEvent?.defaultPrevented) {
      this.#showNativePopup(control);
    }
    return valid;
  }

  /** @internal */
  [SYNC_DISABLED](next: boolean): void {
    if (
      this.isConnected
      && !this.$ce()
      && this.matches(':defined')
      && this.hasAttribute('disabled') !== next
    ) {
      if (next) this.setAttribute('disabled', '');
      else this.removeAttribute('disabled');
    }
    this.#applyValidity();
    if (this.isDisabled) {
      this.internals.setFormValue(null);
    }
    if ((this.#flags & FLAG_FORM_HYDRATED) !== 0 && this.$ce()) {
      this.#applyFormDisabled();
    }
  }

  #currentValidationControl(): NativeValidationControl | undefined {
    const source = this.#validationSource;
    if (typeof source === 'function') {
      this.#validationControl = source() ?? undefined;
    } else if (typeof source === 'string') {
      const candidate = (this as Record<string, unknown>)[source];
      this.#validationControl =
        candidate && typeof (candidate as NativeValidationControl).reportValidity === 'function'
          ? (candidate as NativeValidationControl)
          : undefined;
    }
    return this.#validationControl;
  }

  #isControlFocused(control: NativeValidationControl): boolean {
    const hostRoot = this.getRootNode();
    const controlRoot = typeof control.getRootNode === 'function'
      ? control.getRootNode()
      : this.shadowRoot;
    if (controlRoot && 'activeElement' in controlRoot) {
      const active = (controlRoot as Document | ShadowRoot).activeElement;
      if (active === control) return true;
      if (active !== null && controlRoot !== hostRoot) return false;
    }
    return Boolean(
      hostRoot
      && 'activeElement' in hostRoot
      && (hostRoot as Document | ShadowRoot).activeElement === this,
    );
  }

  #applyFormDisabled(): void {
    const disabled = this.isDisabled;
    const synced = (this.#flags & FLAG_SYNCED_DISABLED) !== 0;
    if (disabled === synced) return;
    if (disabled) this.#flags |= FLAG_SYNCED_DISABLED;
    else this.#flags &= ~FLAG_SYNCED_DISABLED;
    this.$syncFormDisabled(disabled);
    this[REQUEST_UPDATE]('isDisabled');
  }

  #resolveAnchor(): HTMLElement | undefined {
    const probe = this.#probeAnchor;
    if (probe && isShadowIncludingDescendant(this, probe)) return probe;
    const anchor = this.$validationAnchor();
    if (!anchor) return undefined;
    return isShadowIncludingDescendant(this, anchor) ? anchor : undefined;
  }

  #applyValidity(): void {
    this.#clearNativeValidity?.();
    if (this.isDisabled || (this.#customValidity === '' && !this.#validityFlags)) {
      this.#flags &= ~FLAG_POPUP_QUEUED;
      ++this.#reportSeq;
      this.#clearProbe?.(false);
      if (this.#probeTimer !== undefined) {
        clearTimeout(this.#probeTimer);
        this.#probeTimer = undefined;
      }
      this.internals.setValidity({});
      return;
    }
    this.#syncValidityAnchor(this.#resolveAnchor(), false);
  }

  #syncValidityAnchor(anchor: HTMLElement | undefined, fallbackToLive: boolean): void {
    if (this.isDisabled) return;
    const custom = this.#customValidity;
    const baseFlags = this.#validityFlags;
    let flags: ValidityStateFlags | undefined;
    let message: string;
    if (custom !== '') {
      flags = baseFlags ? { ...baseFlags, customError: true } : { customError: true };
      message = custom;
    } else if (baseFlags) {
      flags = baseFlags;
      message = this.#validityMessage ?? '';
    } else if (fallbackToLive) {
      flags = extractValidityFlags(this.internals.validity);
      message = this.internals.validationMessage;
    } else {
      return;
    }
    if (!flags || message === '') return;
    if (anchor) this.internals.setValidity(flags, message, anchor);
    else this.internals.setValidity(flags, message);
  }

  #schedulePopupReport(event: Event, confirmed: boolean): void {
    const seq = ++this.#reportSeq;
    if (confirmed) this.#flags |= FLAG_POPUP_QUEUED;
    else this.#flags &= ~FLAG_POPUP_QUEUED;
    const finish = (): void => {
      if (seq !== this.#reportSeq) return;
      this.#flags &= ~FLAG_POPUP_QUEUED;
      if (event.defaultPrevented) {
        this.#clearProbe?.(false);
        return;
      }
      const control = this.#currentValidationControl();
      if (!control || !this.isConnected || this.internals.validity.valid) {
        this.#clearProbe?.(false);
        return;
      }
      if (this.#isControlFocused(control)) {
        this.#clearProbe?.(true);
        this.#showNativePopup(control);
      }
    };
    queueMicrotask(() => {
      if (seq !== this.#reportSeq) return;
      if (event.defaultPrevented) {
        this.#flags &= ~FLAG_POPUP_QUEUED;
        this.#clearProbe?.(false);
        return;
      }
      if (event.eventPhase) {
        const control = confirmed ? undefined : this.#currentValidationControl();
        if (confirmed || (control && this.#isControlFocused(control))) {
          this.#clearProbe?.(false);
          if (this.#probeTimer !== undefined) clearTimeout(this.#probeTimer);
          this.#probeTimer = setTimeout(() => {
            this.#probeTimer = undefined;
            finish();
          }, 0);
        }
        return;
      }
      finish();
    });
  }

  #focusContainer(control: NativeValidationControl): Node | undefined {
    if (!this.isConnected || !control.isConnected) return undefined;
    if (!isShadowIncludingDescendant(this, control)) return undefined;
    const hostRoot = this.getRootNode();
    const controlRoot = typeof control.getRootNode === 'function'
      ? control.getRootNode()
      : this.shadowRoot;
    const container: Node =
      controlRoot && controlRoot !== hostRoot && 'host' in controlRoot
        ? controlRoot
        : this;
    return typeof container.addEventListener === 'function' ? container : undefined;
  }

  #armFocusWatch(event: Event, control: NativeValidationControl): void {
    const container = this.#focusContainer(control);
    if (!container) return;

    const seq = this.#reportSeq;
    const clearWatch = (): void => {
      if (this.#clearProbe !== clearWatch) return;
      this.#clearProbe = undefined;
      if (this.#probeTimer !== undefined) {
        clearTimeout(this.#probeTimer);
        this.#probeTimer = undefined;
      }
      container.removeEventListener('focus', onFocus, true);
    };

    const onFocus = (focusEvent: Event): void => {
      const current = this.#currentValidationControl();
      if (!current || focusEvent.target !== current) return;
      clearWatch();
      if (!event.defaultPrevented && this.isConnected && !this.internals.validity.valid) {
        this.#schedulePopupReport(event, true);
      }
    };

    this.#clearProbe = clearWatch;
    container.addEventListener('focus', onFocus, true);
    if (this.#probeTimer !== undefined) clearTimeout(this.#probeTimer);
    this.#probeTimer = setTimeout(() => {
      clearWatch();
      if (seq !== this.#reportSeq || event.defaultPrevented) return;
      const current = this.#currentValidationControl();
      if (
        current
        && this.isConnected
        && !this.internals.validity.valid
        && this.#isControlFocused(current)
      ) {
        this.#showNativePopup(current);
      }
    }, 0);
  }

  #armFocusProbe(event: Event, control: NativeValidationControl): void {
    const container = this.#focusContainer(control);
    if (!container || typeof (container as ParentNode).appendChild !== 'function') return;
    const doc = this.ownerDocument ?? (typeof document !== 'undefined' ? document : undefined);
    if (!doc || typeof doc.createElement !== 'function') return;

    const probe = doc.createElement('span');
    probe.tabIndex = -1;
    probe.setAttribute('aria-hidden', 'true');
    if (probe.style) {
      probe.style.cssText =
        'position:fixed;display:block;visibility:visible;top:0;left:0;width:0;height:0;opacity:0;pointer-events:none;outline:none';
    }

    const clearProbe = (restore: boolean): void => {
      if (this.#clearProbe !== clearProbe) return;
      this.#clearProbe = undefined;
      if (this.#probeAnchor === probe) this.#probeAnchor = undefined;
      if (this.#probeTimer !== undefined) {
        clearTimeout(this.#probeTimer);
        this.#probeTimer = undefined;
      }
      for (let i = 0; i < PROBE_FOCUS_EVENTS.length; i++) {
        container.removeEventListener(PROBE_FOCUS_EVENTS[i], onFocusEvent, true);
      }
      if (typeof probe.remove === 'function') probe.remove();
      else probe.parentNode?.removeChild(probe);
      if (restore && this.isConnected) {
        this.#syncValidityAnchor(this.#resolveAnchor(), true);
      }
    };

    const onFocusEvent = (focusEvent: Event): void => {
      const related = (focusEvent as FocusEvent).relatedTarget;
      if (focusEvent.target !== probe && related !== probe) {
        if (focusEvent.type === 'blur' && focusEvent.target === control) clearProbe(true);
        return;
      }
      focusEvent.stopImmediatePropagation();
      if (focusEvent.type === 'focus' && focusEvent.target === probe) {
        if (typeof control.focus === 'function') control.focus({ preventScroll: true });
        clearProbe(true);
        if (!event.defaultPrevented && this.isConnected && !this.internals.validity.valid) {
          this.#schedulePopupReport(event, true);
        }
      }
    };

    this.#clearProbe = clearProbe;
    this.#probeAnchor = probe;
    for (let i = 0; i < PROBE_FOCUS_EVENTS.length; i++) {
      container.addEventListener(PROBE_FOCUS_EVENTS[i], onFocusEvent, true);
    }
    try {
      (container as ParentNode).appendChild(probe);
      this.#syncValidityAnchor(probe, true);
    } catch {
      clearProbe(false);
      return;
    }

    if (this.#probeTimer !== undefined) clearTimeout(this.#probeTimer);
    this.#probeTimer = setTimeout(() => {
      this.#probeTimer = undefined;
      clearProbe(true);
    }, 0);
  }

  #attachInvalidListener(): void {
    if (this.#invalidListener) return;
    const listener = (event: Event): void => {
      if (
        event.defaultPrevented
        || (this.#flags & (FLAG_SUPPRESS_INVALID | FLAG_POPUP_QUEUED)) !== 0
      ) {
        return;
      }
      ++this.#reportSeq;
      this.#clearProbe?.(true);
      if (this.#probeTimer !== undefined) {
        clearTimeout(this.#probeTimer);
        this.#probeTimer = undefined;
      }
      const initialControl = this.#currentValidationControl();
      if (initialControl && this.#isControlFocused(initialControl)) {
        this.#armFocusProbe(event, initialControl);
        return;
      }
      this.#schedulePopupReport(event, false);
      if (initialControl) this.#armFocusWatch(event, initialControl);
    };
    this.#invalidListener = listener;
    this.addEventListener('invalid', listener);
  }

  #showNativePopup(control: NativeValidationControl): void {
    if (!this.isConnected || !control.isConnected) return;
    if (!isShadowIncludingDescendant(this, control)) return;
    const message = this.internals.validationMessage;
    const liveFlags = extractValidityFlags(this.internals.validity);
    if (message && control.validationMessage !== message) {
      this.#clearNativeValidity?.();
      const priorCustom = control.validity.customError ? control.validationMessage : '';
      control.setCustomValidity(message);
      const root = typeof control.getRootNode === 'function' ? control.getRootNode() : null;
      const captureTarget: EventTarget =
        root && root !== control && typeof root.addEventListener === 'function'
          ? (root === this.ownerDocument ? (this.contains(control) ? this : control) : root)
          : control;
      const onInput = (event: Event): void => {
        if (captureTarget !== control && event.target !== control) return;
        clear();
      };
      const clear = (): void => {
        captureTarget.removeEventListener('input', onInput, true);
        if (control.validity.customError && control.validationMessage === message) {
          control.setCustomValidity(priorCustom);
        }
        if (this.#clearNativeValidity === clear) this.#clearNativeValidity = undefined;
      };
      this.#clearNativeValidity = clear;
      captureTarget.addEventListener('input', onInput, true);
    }
    if (liveFlags && message) {
      const anchor = this.#resolveAnchor() ?? control;
      this.internals.setValidity({});
      this.internals.setValidity(liveFlags, message, anchor);
    }
    control.reportValidity();
  }

  #teardownValidation(releaseNode: boolean): void {
    this.#flags &= ~FLAG_POPUP_QUEUED;
    ++this.#reportSeq;
    this.#clearProbe?.(this.isConnected);
    if (this.#probeTimer !== undefined) {
      clearTimeout(this.#probeTimer);
      this.#probeTimer = undefined;
    }
    if (this.#invalidListener) {
      this.removeEventListener('invalid', this.#invalidListener);
      this.#invalidListener = undefined;
    }
    this.#clearNativeValidity?.();
    if (releaseNode && this.#validationSource !== undefined) {
      this.#validationControl = undefined;
    }
  }
}

attr({ mode: 'boolean' })(WebUIFormElement.prototype, 'disabled');
const disabledDescriptor = Object.getOwnPropertyDescriptor(
  WebUIFormElement.prototype,
  'disabled',
);
if (disabledDescriptor?.set) {
  const baseDisabledSet = disabledDescriptor.set;
  Object.defineProperty(WebUIFormElement.prototype, 'disabled', {
    ...disabledDescriptor,
    set(this: WebUIFormElement, value: boolean) {
      const prevDisabled = Boolean(this.disabled);
      const prevEffective = this.isDisabled;
      baseDisabledSet.call(this, value);
      if (Boolean(this.disabled) !== prevDisabled || this.isDisabled !== prevEffective) {
        this[SYNC_DISABLED](Boolean(this.disabled));
      }
    },
  });
}
