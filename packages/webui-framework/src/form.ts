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

  #formDisabled = false;
  #syncedDisabled = false;
  #formHydrated = false;
  #customValidity = '';
  #validityFlags: ValidityStateFlags | undefined;
  #validityMessage: string | undefined;
  #validityAnchor: HTMLElement | undefined;
  #validationControl: NativeValidationControl | undefined;
  #invalidListener: ((event: Event) => void) | undefined;
  #clearNativeValidity: (() => void) | undefined;
  #reportTimer: ReturnType<typeof setTimeout> | undefined;
  #reportingNative = false;

  /**
   * Effective disabled state: `true` when either the authored `disabled`
   * attribute/property is set or an ancestor `<fieldset disabled>` disables
   * this control via `formDisabledCallback`.
   */
  get isDisabled(): boolean {
    return this.disabled || this.#formDisabled;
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
    return this.internals.checkValidity();
  }

  /**
   * Check and report validity. When `$delegateNativeValidation()` is active,
   * delegates interactive popup display to the inner native control.
   */
  reportValidity(): boolean {
    const control = this.#validationControl;
    return control ? this.$reportNativeValidity(control) : this.internals.reportValidity();
  }

  /**
   * Set or clear a custom validation error message. Stored separately from
   * constraint flags so subsequent `$setValidity()` updates never wipe out an
   * active custom message, and updated messages immediately supersede stale
   * `validationMessage` values.
   */
  setCustomValidity(message: string): void {
    const next = String(message);
    if (next === '' && this.#validityFlags?.customError) {
      delete this.#validityFlags.customError;
      this.#validityFlags = extractValidityFlags(this.#validityFlags);
      if (!this.#validityFlags) this.#validityMessage = undefined;
    }
    this.#customValidity = next;
    this.#applyValidity();
  }

  /**
   * Browser FACE disabled reaction. Records `<fieldset disabled>` / disabled
   * state without mutating the authored `disabled` attribute, and defers
   * `$syncFormDisabled()` until hydrated and connected so `w-ref` targets exist.
   */
  formDisabledCallback(disabled: boolean): void {
    this.#formDisabled = disabled;
    this.#applyValidity();
    if (this.#formHydrated && this.$canRunAuthoredEffects()) {
      this.#applyFormDisabled();
    }
  }

  override connectedCallback(): void {
    super.connectedCallback();
    if (this.#validationControl && this.isConnected && !this.#invalidListener) {
      this.#attachInvalidListener();
    }
  }

  override disconnectedCallback(): void {
    this.#teardownValidation(false);
    super.disconnectedCallback();
  }

  override $destroy(): void {
    this.#teardownValidation(true);
    this.#formHydrated = false;
    this.#syncedDisabled = false;
    this.#validityAnchor = undefined;
    super.$destroy();
  }

  protected override $reconcileAuthoredState(): boolean {
    if (!super.$reconcileAuthoredState()) return false;
    this.#formHydrated = true;
    this.#applyFormDisabled();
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
    return this.#validityAnchor ?? this.#validationControl;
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
   * Automatically clears validity when `this.isDisabled` is `true`, preserves
   * any active `setCustomValidity()` message, and validates anchor containment
   * so detached or pre-hydration anchors never throw `NotFoundError`.
   */
  protected $setValidity(
    flags?: ValidityStateFlags,
    message?: string,
    anchor?: HTMLElement,
  ): void {
    const copied = extractValidityFlags(flags);
    this.#validityFlags = copied;
    this.#validityMessage = copied ? (message ?? '') : undefined;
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
   * FACE validation-popup bug. Pass `null` to detach. Listeners and pending
   * timers are cleaned up automatically on disconnect and teardown.
   */
  protected $delegateNativeValidation(
    control: NativeValidationControl | null | undefined,
  ): void {
    const next = control ?? undefined;
    if (this.#validationControl === next) {
      if (next && this.isConnected && !this.#invalidListener) {
        this.#attachInvalidListener();
      }
      return;
    }
    this.#teardownValidation(false);
    this.#validationControl = next;
    if (next && this.isConnected) {
      this.#attachInvalidListener();
    }
  }

  /**
   * Report validity via `this.internals.reportValidity()` and, when invalid,
   * delegate interactive popup presentation to the inner native control.
   */
  protected $reportNativeValidity(
    control: NativeValidationControl | null | undefined = this.#validationControl,
  ): boolean {
    const prev = this.#reportingNative;
    this.#reportingNative = true;
    let valid: boolean;
    try {
      valid = this.internals.reportValidity();
    } finally {
      this.#reportingNative = prev;
    }
    if (!valid && control) this.#showNativePopup(control);
    return valid;
  }

  #applyFormDisabled(): void {
    const disabled = this.isDisabled;
    if (disabled === this.#syncedDisabled) return;
    this.#syncedDisabled = disabled;
    this.$syncFormDisabled(disabled);
    this[REQUEST_UPDATE]('isDisabled');
  }

  #resolveAnchor(): HTMLElement | undefined {
    const anchor = this.$validationAnchor();
    if (!anchor || anchor === this) return undefined;
    return this.shadowRoot?.contains(anchor) || this.contains(anchor)
      ? anchor
      : undefined;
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
      if (event.defaultPrevented || this.#reportingNative || this.#reportTimer !== undefined) {
        return;
      }
      this.#reportTimer = setTimeout(() => {
        this.#reportTimer = undefined;
        const control = this.#validationControl;
        if (!control || !this.isConnected || this.internals.validity.valid) return;
        const root = this.getRootNode() as Document | ShadowRoot;
        if (root.activeElement === this || this.shadowRoot?.activeElement === control) {
          this.#showNativePopup(control);
        }
      }, 0);
    };
    this.#invalidListener = listener;
    this.addEventListener('invalid', listener);
  }

  #showNativePopup(control: NativeValidationControl): void {
    if (!this.isConnected || !control.isConnected) return;
    if (!this.shadowRoot?.contains(control) && !this.contains(control)) return;
    const message = this.internals.validationMessage;
    if (message && control.validationMessage !== message) {
      this.#clearNativeValidity?.();
      control.setCustomValidity(message);
      const clear = (): void => {
        control.removeEventListener('input', clear);
        control.setCustomValidity('');
        if (this.#clearNativeValidity === clear) this.#clearNativeValidity = undefined;
      };
      this.#clearNativeValidity = clear;
      control.addEventListener('input', clear, { once: true });
    }
    control.reportValidity();
  }

  #teardownValidation(clearControl: boolean): void {
    if (this.#reportTimer !== undefined) {
      clearTimeout(this.#reportTimer);
      this.#reportTimer = undefined;
    }
    if (this.#invalidListener) {
      this.removeEventListener('invalid', this.#invalidListener);
      this.#invalidListener = undefined;
    }
    this.#clearNativeValidity?.();
    if (clearControl) this.#validationControl = undefined;
  }
}

attr({ mode: 'boolean' })(WebUIFormElement.prototype, 'disabled');
