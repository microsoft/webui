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
const FLAG_POPUP_QUEUED = 16;

const PROBE_FOCUS_EVENTS = ['blur', 'focusout', 'focus', 'focusin'] as const;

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

  /** Always preserve pre-hydration edits and caret selection even on hand-authored unflagged templates. */
  protected override readonly $fc = 1 as const;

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
    const controlRoot = typeof control.getRootNode === 'function'
      ? control.getRootNode()
      : this.shadowRoot;
    if (controlRoot && 'activeElement' in controlRoot) {
      const active = (controlRoot as Document | ShadowRoot).activeElement;
      if (active === control) return true;
      if (active !== null && controlRoot !== hostRoot) return false;
    }
    return Boolean(
      hostRoot &&
      'activeElement' in hostRoot &&
      (hostRoot as Document | ShadowRoot).activeElement === this,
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
        // Still inside `invalid` dispatch (e.g. a listener focused the control
        // during a native submit). Wait for dispatch to complete before checking
        // `event.defaultPrevented` so later listeners can cancel the popup, and
        // always defer confirmed reports so FLAG_POPUP_QUEUED is released even
        // if focus moved away before dispatch finished.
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

  /**
   * Watch for Blink focusing the unfocused inner control during native submit
   * clicks or Enter-key submits, where microtasks drain after `invalid` before
   * `ValidateInteractively()` focuses the anchor. When `focus` lands on the
   * current delegated control, disarm immediately and report via
   * `queueMicrotask()`; if `focus` propagation was stopped before reaching this
   * tree scope, fall back on the guarded end-of-turn timeout.
   */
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
    if (this.#probeTimer !== undefined) {
      clearTimeout(this.#probeTimer);
    }
    this.#probeTimer = setTimeout(() => {
      clearWatch();
      if (seq !== this.#reportSeq || event.defaultPrevented) return;
      const current = this.#currentValidationControl();
      if (
        current &&
        this.isConnected &&
        !this.internals.validity.valid &&
        this.#isControlFocused(current)
      ) {
        this.#showNativePopup(current);
      }
    }, 0);
  }

  /**
   * When the inner control is already focused at `invalid`, interactive form
   * validation (`form.reportValidity()` / `form.requestSubmit()`) would not
   * emit a `focus` event on it. Temporarily anchor FACE validity to a
   * transient hidden probe in the control's tree scope so only interactive
   * validation on the first unhandled invalid field focuses the probe, while
   * silent `form.checkValidity()` and canceled `invalid` events leave focus
   * undisturbed.
   */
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
        if (focusEvent.type === 'blur' && focusEvent.target === control) {
          clearProbe(true);
        }
        return;
      }
      focusEvent.stopImmediatePropagation();
      if (focusEvent.type === 'focus' && focusEvent.target === probe) {
        // Restore focus to the inner control BEFORE removing the probe so focus
        // never leaves the shadow tree and host never emits blur/focusout.
        if (typeof control.focus === 'function') {
          control.focus({ preventScroll: true });
        }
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

    if (this.#probeTimer !== undefined) {
      clearTimeout(this.#probeTimer);
    }
    // Keep the untriggered probe armed through the current task so native
    // submit clicks (whose microtasks drain before Blink focuses the anchor)
    // still observe the probe focus transition.
    this.#probeTimer = setTimeout(() => {
      this.#probeTimer = undefined;
      clearProbe(true);
    }, 0);
  }

  #attachInvalidListener(): void {
    if (this.#invalidListener) return;
    const listener = (event: Event): void => {
      if (
        event.defaultPrevented ||
        (this.#flags & (FLAG_SUPPRESS_INVALID | FLAG_POPUP_QUEUED)) !== 0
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
      if (initialControl) {
        this.#armFocusWatch(event, initialControl);
      }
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
    // Dismiss Blink's silent FACE validation bubble by briefly clearing and
    // immediately restoring live ElementInternals validity before calling
    // control.reportValidity(). Blink hides the FACE bubble on the valid
    // transition and does not reopen it on restore, keeping the host invalid
    // during control's synchronous `invalid` listeners while letting Chromium
    // emit the inner control's native role="alert" AX node cleanly.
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
