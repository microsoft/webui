// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * WebUIFormElement — opt-in Form-Associated Custom Element (FACE) base class.
 *
 * Shipped as a separate tree-shakeable subpath (`@microsoft/webui-framework/form.js`)
 * so components that do not participate in HTML forms pay 0 bytes.
 */

import { WebUIElement } from './element.js';
import { attr } from './decorators.js';
import { REQUEST_UPDATE } from './render-scheduler.js';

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

const SYNC_DISABLED = Symbol('webui.syncDisabled');

/**
 * Snapshot truthy flags from a `ValidityStateFlags` dictionary or a live
 * `ValidityState` object (whose properties live on `ValidityState.prototype`
 * rather than as own enumerable keys). Returns `undefined` when valid so the
 * common valid path allocates nothing.
 */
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

/**
 * Iterative shadow-including descendant check (no recursion).
 * Follows nested `ShadowRoot.host` chains so controls and anchors inside child
 * shadow trees are recognized just as `ElementInternals.setValidity()` requires.
 */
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
 * Opt-in base class for Form-Associated Custom Elements (FACE).
 *
 * Provides `ElementInternals` attachment, spec-compliant form/validity getters
 * and methods, hydration-safe `<fieldset disabled>` tracking, custom-validity
 * preservation, `CustomStateSet` toggles, and optional Chromium validation-popup
 * delegation for wrapped shadow controls.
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
  #reportTimer: ReturnType<typeof setTimeout> | undefined;

  /**
   * Effective disabled state: `true` when either the authored `disabled`
   * attribute/property is set or an ancestor `<fieldset disabled>` disables
   * this control via `formDisabledCallback`.
   */
  get isDisabled(): boolean {
    return this.disabled || (this.#flags & FLAG_FORM_DISABLED) !== 0;
  }

  /** Owning `<form>` element, or `null` if unassociated. */
  get form(): HTMLFormElement | null {
    return this.internals.form;
  }

  /** Associated `<label>` elements (live `NodeList`, zero allocation). */
  get labels(): NodeList {
    return this.internals.labels;
  }

  /** Current `ValidityState` managed via `ElementInternals`. */
  get validity(): ValidityState {
    return this.internals.validity;
  }

  /** Current validation message (`""` when valid). */
  get validationMessage(): string {
    return this.internals.validationMessage;
  }

  /** Whether this control participates in constraint validation. */
  get willValidate(): boolean {
    return this.internals.willValidate;
  }

  /** Check validity without reporting UI; fires `invalid` when invalid. */
  checkValidity(): boolean {
    const prev = this.#flags & FLAG_SUPPRESS_INVALID;
    this.#flags |= FLAG_SUPPRESS_INVALID;
    try {
      return this.internals.checkValidity();
    } finally {
      if (!prev) this.#flags &= ~FLAG_SUPPRESS_INVALID;
    }
  }

  /**
   * Check and report validity. When `$delegateNativeValidation()` is active,
   * delegates interactive popup display to the inner native control unless an
   * `invalid` listener cancels the event.
   */
  reportValidity(): boolean {
    const control = this.#currentValidationControl();
    return control ? this.$reportNativeValidity(control) : this.internals.reportValidity();
  }

  /**
   * Set or clear a custom validation error message. Stored separately from
   * subclass `$setValidity()` flags so subsequent `$setValidity()` updates
   * never wipe out an active custom message, clearing via `setCustomValidity('')`
   * preserves active `$setValidity()` flags (including subclass `customError`),
   * and updated messages immediately supersede stale `validationMessage` values.
   */
  setCustomValidity(message: string): void {
    this.#customValidity = String(message);
    this.#applyValidity();
  }

  /**
   * Browser FACE disabled reaction. Records `<fieldset disabled>` / disabled
   * state without mutating the authored `disabled` attribute, and defers
   * `$syncFormDisabled()` until hydrated and connected so `w-ref` targets exist.
   */
  formDisabledCallback(disabled: boolean): void {
    if (disabled) this.#flags |= FLAG_FORM_DISABLED;
    else this.#flags &= ~FLAG_FORM_DISABLED;
    this.#applyValidity();
    if ((this.#flags & FLAG_FORM_HYDRATED) !== 0 && this.$canRunAuthoredEffects()) {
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

  protected override $reconcileAuthoredState(): boolean {
    if (!super.$reconcileAuthoredState()) return false;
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

  /**
   * Hook invoked whenever effective `isDisabled` changes while hydrated and
   * connected, and once during hydration/reconnect if disabled state arrived
   * pre-hydration (e.g., ancestor `<fieldset disabled>` during upgrade or
   * `w-hydrate="lazy"`).
   */
  protected $syncFormDisabled(_disabled: boolean): void {
  }

  /**
   * Default validation anchor for `$setValidity()` and `setCustomValidity()`.
   * Subclasses may override this to return a `w-ref` shadow control.
   */
  protected $validationAnchor(): HTMLElement | undefined {
    const anchor = this.#validityAnchor;
    if (anchor && isShadowIncludingDescendant(this, anchor)) return anchor;
    return this.#currentValidationControl();
  }

  /**
   * Submit this control's form value and optional restoration state.
   * Automatically submits `null` whenever `this.isDisabled` is `true`.
   */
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

  /**
   * Update constraint validity flags, message, and optional anchor.
   * Requires a non-empty `message` whenever any flag in `flags` is `true`
   * (matching `ElementInternals.setValidity()`), throwing `TypeError` before
   * mutating internal state if omitted or empty. Automatically clears validity
   * when `this.isDisabled` is `true`, preserves any active `setCustomValidity()`
   * message, and validates anchor containment so detached or pre-hydration
   * anchors never throw `NotFoundError`.
   */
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

  /** Toggle a custom CSS `:state(name)` entry on `this.internals.states`. */
  protected $setState(name: string, active: boolean): void {
    const states = this.internals.states;
    if (!states) return;
    if (active) states.add(name);
    else states.delete(name);
  }

  /**
   * Opt in to delegating interactive validation popups to an inner shadow
   * `<input>`, `<textarea>`, or `<select>`, working around Chromium's silent
   * FACE validation-popup bug. Accepts either a control node (automatically
   * rebound across structural remounts when backed by a `w-ref` property) or a
   * resolver function. Pass `null` to detach. Listeners and pending timers are
   * cleaned up automatically on disconnect and teardown.
   */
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
          first !== 36 /* $ */ &&
          first !== 95 /* _ */ &&
          (this as Record<string, unknown>)[key] === target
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

  /**
   * Report validity via `this.internals.reportValidity()` and, when invalid
   * and the dispatched `invalid` event was not canceled, delegate interactive
   * popup presentation to the inner native control.
   */
  protected $reportNativeValidity(
    control: NativeValidationControl | null | undefined = this.#currentValidationControl(),
  ): boolean {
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
      this.isConnected &&
      !this.$canRunAuthoredEffects() &&
      this.matches(':defined') &&
      this.hasAttribute('disabled') !== next
    ) {
      if (next) this.setAttribute('disabled', '');
      else this.removeAttribute('disabled');
    }
    this.#applyValidity();
    if (this.isDisabled) {
      this.internals.setFormValue(null);
    }
    if ((this.#flags & FLAG_FORM_HYDRATED) !== 0 && this.$canRunAuthoredEffects()) {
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
    if (hostRoot && 'activeElement' in hostRoot && (hostRoot as Document | ShadowRoot).activeElement === this) {
      return true;
    }
    const controlRoot = typeof control.getRootNode === 'function'
      ? control.getRootNode()
      : this.shadowRoot;
    return Boolean(
      controlRoot &&
      'activeElement' in controlRoot &&
      (controlRoot as Document | ShadowRoot).activeElement === control,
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
    const anchor = this.$validationAnchor();
    if (!anchor) return undefined;
    return isShadowIncludingDescendant(this, anchor) ? anchor : undefined;
  }

  #applyValidity(): void {
    this.#clearNativeValidity?.();
    if (this.isDisabled) {
      this.internals.setValidity({});
      return;
    }
    const custom = this.#customValidity;
    const baseFlags = this.#validityFlags;
    if (custom !== '') {
      const merged: ValidityStateFlags = baseFlags
        ? { ...baseFlags, customError: true }
        : { customError: true };
      const anchor = this.#resolveAnchor();
      if (anchor) this.internals.setValidity(merged, custom, anchor);
      else this.internals.setValidity(merged, custom);
      return;
    }
    if (baseFlags) {
      const message = this.#validityMessage ?? '';
      const anchor = this.#resolveAnchor();
      if (anchor) this.internals.setValidity(baseFlags, message, anchor);
      else this.internals.setValidity(baseFlags, message);
      return;
    }
    this.internals.setValidity({});
  }

  #attachInvalidListener(): void {
    if (this.#invalidListener) return;
    const listener = (event: Event): void => {
      if (
        event.defaultPrevented ||
        (this.#flags & FLAG_SUPPRESS_INVALID) !== 0 ||
        this.#reportTimer !== undefined
      ) {
        return;
      }
      const initialControl = this.#currentValidationControl();
      if (initialControl && this.#isControlFocused(initialControl)) return;
      this.#reportTimer = setTimeout(() => {
        this.#reportTimer = undefined;
        if (event.defaultPrevented) return;
        const control = this.#currentValidationControl();
        if (!control || !this.isConnected || this.internals.validity.valid) return;
        if (this.#isControlFocused(control)) {
          this.#showNativePopup(control);
        }
      }, 0);
    };
    this.#invalidListener = listener;
    this.addEventListener('invalid', listener);
  }

  #showNativePopup(control: NativeValidationControl): void {
    if (!this.isConnected || !control.isConnected) return;
    if (!isShadowIncludingDescendant(this, control)) return;
    const message = this.internals.validationMessage;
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
    control.reportValidity();
  }

  #teardownValidation(releaseNode: boolean): void {
    if (this.#reportTimer !== undefined) {
      clearTimeout(this.#reportTimer);
      this.#reportTimer = undefined;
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
