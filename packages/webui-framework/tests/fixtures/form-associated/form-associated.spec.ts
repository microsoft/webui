// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

interface FieldHandle extends HTMLElement {
  disabled: boolean;
  isDisabled: boolean;
  name: string;
  value: string;
  required: boolean;
  minLength: string;
  form: HTMLFormElement | null;
  labels: NodeList;
  validity: ValidityState;
  validationMessage: string;
  willValidate: boolean;
  checkValidity(): boolean;
  reportValidity(): boolean;
  setCustomValidity(message: string): void;
  inputEl?: HTMLInputElement;
  syncLog: Array<{ disabled: boolean; refReady: boolean }>;
}

test.describe('form-associated fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/form-associated/fixture.html');
    await page.waitForSelector('#username[data-hydrated]');
  });

  test('participates in FormData, associates form/labels, and resets cleanly via form.reset()', async ({ page }) => {
    const initial = await page.evaluate(() => {
      const form = document.getElementById('main-form') as HTMLFormElement;
      const username = document.getElementById('username') as FieldHandle;
      const entries = Object.fromEntries(new FormData(form).entries());
      return {
        entries,
        sameForm: username.form === form,
        labelCount: username.labels.length,
        labelText: username.labels[0]?.textContent?.trim(),
        valid: username.validity.valid,
        validationMessage: username.validationMessage,
        willValidate: username.willValidate,
      };
    });

    expect(initial).toEqual({
      entries: { username: 'ada', bio: 'pioneer' },
      sameForm: true,
      labelCount: 1,
      labelText: 'Username',
      valid: true,
      validationMessage: '',
      willValidate: true,
    });

    // User typing updates FormData and activates CustomStateSet :state(dirty).
    const input = page.locator('#username').locator('.control');
    await input.fill('grace');
    const afterInput = await page.evaluate(() => {
      const form = document.getElementById('main-form') as HTMLFormElement;
      const username = document.getElementById('username') as FieldHandle;
      return {
        entries: Object.fromEntries(new FormData(form).entries()),
        matchesDirty: username.matches(':state(dirty)'),
        matchesEmpty: username.matches(':state(empty)'),
        hostAttrs: username.getAttributeNames().sort(),
        borderColor: getComputedStyle(username.shadowRoot!.querySelector('.control')!).borderColor,
      };
    });

    expect(afterInput.entries).toEqual({ username: 'grace', bio: 'pioneer' });
    expect(afterInput.matchesDirty).toBe(true);
    expect(afterInput.matchesEmpty).toBe(false);
    expect(afterInput.borderColor).toBe('rgb(0, 120, 212)');
    expect(afterInput.hostAttrs).not.toContain('dirty');
    expect(afterInput.hostAttrs).not.toContain('empty');

    // form.reset() runs formResetCallback(), restores defaultValue, and clears :state(dirty).
    const afterReset = await page.evaluate(() => {
      const form = document.getElementById('main-form') as HTMLFormElement;
      const username = document.getElementById('username') as FieldHandle;
      form.reset();
      return {
        entries: Object.fromEntries(new FormData(form).entries()),
        value: username.value,
        inputValue: username.inputEl?.value,
        matchesDirty: username.matches(':state(dirty)'),
      };
    });

    expect(afterReset).toEqual({
      entries: { username: 'ada', bio: 'pioneer' },
      value: 'ada',
      inputValue: 'ada',
      matchesDirty: false,
    });
  });

  test('handles pre-hydration and post-hydration <fieldset disabled> without mutating authored disabled', async ({ page }) => {
    // 1. Eager control inside pre-disabled <fieldset>.
    const preDisabled = await page.evaluate(() => {
      const locked = document.getElementById('locked') as FieldHandle;
      const form = document.getElementById('main-form') as HTMLFormElement;
      return {
        hasDisabledAttr: locked.hasAttribute('disabled'),
        disabledProp: locked.disabled,
        isDisabled: locked.isDisabled,
        innerDisabled: locked.inputEl?.disabled,
        syncLog: locked.syncLog,
        inFormData: new FormData(form).has('locked'),
      };
    });

    expect(preDisabled).toEqual({
      hasDisabledAttr: false,
      disabledProp: false,
      isDisabled: true,
      innerDisabled: true,
      syncLog: [{ disabled: true, refReady: true }],
      inFormData: false,
    });

    // Re-enabling pre-disabled <fieldset> restores inner input and FormData.
    const reEnabled = await page.evaluate(() => {
      const fs = document.getElementById('pre-disabled-fieldset') as HTMLFieldSetElement;
      const locked = document.getElementById('locked') as FieldHandle;
      const form = document.getElementById('main-form') as HTMLFormElement;
      fs.disabled = false;
      return {
        hasDisabledAttr: locked.hasAttribute('disabled'),
        isDisabled: locked.isDisabled,
        innerDisabled: locked.inputEl?.disabled,
        syncLog: locked.syncLog,
        lockedValue: new FormData(form).get('locked'),
      };
    });

    expect(reEnabled).toEqual({
      hasDisabledAttr: false,
      isDisabled: false,
      innerDisabled: false,
      syncLog: [
        { disabled: true, refReady: true },
        { disabled: false, refReady: true },
      ],
      lockedValue: 'secret',
    });

    // 2. Post-hydration <fieldset disabled> toggle.
    const postToggle = await page.evaluate(() => {
      const fs = document.getElementById('toggle-fieldset') as HTMLFieldSetElement;
      const bio = document.getElementById('bio') as FieldHandle;
      const form = document.getElementById('main-form') as HTMLFormElement;

      fs.disabled = true;
      const whileDisabled = {
        hasDisabledAttr: bio.hasAttribute('disabled'),
        disabledProp: bio.disabled,
        isDisabled: bio.isDisabled,
        innerDisabled: bio.inputEl?.disabled,
        inFormData: new FormData(form).has('bio'),
      };

      fs.disabled = false;
      const afterRestore = {
        hasDisabledAttr: bio.hasAttribute('disabled'),
        disabledProp: bio.disabled,
        isDisabled: bio.isDisabled,
        innerDisabled: bio.inputEl?.disabled,
        bioValue: new FormData(form).get('bio'),
      };
      return { whileDisabled, afterRestore, syncLog: bio.syncLog };
    });

    expect(postToggle.whileDisabled).toEqual({
      hasDisabledAttr: false,
      disabledProp: false,
      isDisabled: true,
      innerDisabled: true,
      inFormData: false,
    });
    expect(postToggle.afterRestore).toEqual({
      hasDisabledAttr: false,
      disabledProp: false,
      isDisabled: false,
      innerDisabled: false,
      bioValue: 'pioneer',
    });
    expect(postToggle.syncLog).toEqual([
      { disabled: true, refReady: true },
      { disabled: false, refReady: true },
    ]);
  });

  test('defers pre-hydration <fieldset disabled> and form.reset() safely for w-hydrate="lazy" until scrolled into view', async ({ page }) => {
    // Before scrolling into view, lazy-input is unhydrated, has no mutated disabled attr,
    // has recorded isDisabled === true, and has NOT called $syncFormDisabled with missing refs.
    // Calling form.reset() while still unhydrated must queue the reset without throwing or
    // clobbering the authored default value.
    const beforeHydration = await page.evaluate(() => {
      const form = document.getElementById('lazy-form') as HTMLFormElement;
      const lazy = document.getElementById('lazy-input') as FieldHandle & { resetAppliedCount: number };
      form.reset();
      return {
        hydrated: lazy.hasAttribute('data-hydrated'),
        hasDisabledAttr: lazy.hasAttribute('disabled'),
        disabledProp: lazy.disabled,
        isDisabled: lazy.isDisabled,
        value: lazy.value,
        resetAppliedCount: lazy.resetAppliedCount,
        syncLog: lazy.syncLog,
      };
    });

    expect(beforeHydration).toEqual({
      hydrated: false,
      hasDisabledAttr: false,
      disabledProp: false,
      isDisabled: true,
      value: 'deferred',
      resetAppliedCount: 0,
      syncLog: [],
    });

    // Scroll into view so lazy hydration activates and applies the queued reset and disabled sync.
    await page.locator('#lazy-input').scrollIntoViewIfNeeded();
    await page.waitForSelector('#lazy-input[data-hydrated]');

    const afterHydration = await page.evaluate(() => {
      const lazy = document.getElementById('lazy-input') as FieldHandle & { resetAppliedCount: number };
      return {
        hydrated: lazy.hasAttribute('data-hydrated'),
        hasDisabledAttr: lazy.hasAttribute('disabled'),
        isDisabled: lazy.isDisabled,
        value: lazy.value,
        innerValue: lazy.inputEl?.value,
        innerDisabled: lazy.inputEl?.disabled,
        resetAppliedCount: lazy.resetAppliedCount,
        syncLog: lazy.syncLog,
      };
    });

    expect(afterHydration).toEqual({
      hydrated: true,
      hasDisabledAttr: false,
      isDisabled: true,
      value: 'deferred',
      innerValue: 'deferred',
      innerDisabled: true,
      resetAppliedCount: 1,
      syncLog: [{ disabled: true, refReady: true }],
    });
  });

  test('preserves setCustomValidity across constraint updates, supersedes stale messages, and clears cleanly', async ({ page }) => {
    const result = await page.evaluate(() => {
      const username = document.getElementById('username') as FieldHandle;

      // Starts valid with empty validationMessage.
      const initial = {
        valid: username.validity.valid,
        message: username.validationMessage,
      };

      // Empty required value triggers valueMissing and :state(empty).
      username.value = '';
      const missing = {
        valueMissing: username.validity.valueMissing,
        valid: username.validity.valid,
        message: username.validationMessage,
        check: username.checkValidity(),
        matchesEmpty: username.matches(':state(empty)'),
      };

      // Setting custom validity overrides validationMessage while preserving valueMissing.
      username.setCustomValidity('Username is taken.');
      const custom1 = {
        customError: username.validity.customError,
        valueMissing: username.validity.valueMissing,
        message: username.validationMessage,
      };

      // Updating custom validity immediately supersedes stale validationMessage.
      username.setCustomValidity('Username is reserved.');
      const custom2 = {
        message: username.validationMessage,
      };

      // Providing a non-empty value clears valueMissing but MUST NOT wipe out custom validity!
      username.value = 'lovelace';
      const afterValue = {
        valueMissing: username.validity.valueMissing,
        customError: username.validity.customError,
        valid: username.validity.valid,
        message: username.validationMessage,
        matchesEmpty: username.matches(':state(empty)'),
      };

      // Delegated reportValidity fires invalid and returns false.
      let invalidFired = 0;
      username.addEventListener('invalid', () => { invalidFired++; }, { once: true });
      const reported = username.reportValidity();

      // Clearing custom validity returns to valid state with empty validationMessage.
      username.setCustomValidity('');
      const cleared = {
        valid: username.validity.valid,
        customError: username.validity.customError,
        message: username.validationMessage,
        check: username.checkValidity(),
      };

      return { initial, missing, custom1, custom2, afterValue, invalidFired, reported, cleared };
    });

    expect(result.initial).toEqual({ valid: true, message: '' });
    expect(result.missing).toEqual({
      valueMissing: true,
      valid: false,
      message: 'Please fill out this field.',
      check: false,
      matchesEmpty: true,
    });
    expect(result.custom1).toEqual({
      customError: true,
      valueMissing: true,
      message: 'Username is taken.',
    });
    expect(result.custom2).toEqual({ message: 'Username is reserved.' });
    expect(result.afterValue).toEqual({
      valueMissing: false,
      customError: true,
      valid: false,
      message: 'Username is reserved.',
      matchesEmpty: false,
    });
    expect(result.invalidFired).toBe(1);
    expect(result.reported).toBe(false);
    expect(result.cleared).toEqual({
      valid: true,
      customError: false,
      message: '',
      check: true,
    });
  });

  test('merges subclass @attr properties with inherited disabled without clobbering observedAttributes', async ({ page }) => {
    const result = await page.evaluate(() => {
      const bio = document.getElementById('bio') as FieldHandle;
      const form = document.getElementById('main-form') as HTMLFormElement;
      const ctor = customElements.get('form-text-field') as CustomElementConstructor & {
        observedAttributes?: string[];
      };
      const baseCtor = Object.getPrototypeOf(ctor) as { observedAttributes?: string[] };

      // Attribute -> property reaction for both inherited `disabled` and subclass `min-length`/`value`.
      bio.setAttribute('min-length', '5');
      bio.setAttribute('value', 'hi');
      const shortInvalid = {
        minLength: bio.minLength,
        value: bio.value,
        tooShort: bio.validity.tooShort,
        message: bio.validationMessage,
      };

      // Setting host `disabled` attribute updates inherited `disabled` + `isDisabled` and clears validity & FormData.
      bio.setAttribute('disabled', '');
      const hostDisabled = {
        disabled: bio.disabled,
        isDisabled: bio.isDisabled,
        innerDisabled: bio.inputEl?.disabled,
        valid: bio.validity.valid,
        inFormData: new FormData(form).has('bio'),
      };

      // Property -> attribute reflection clears host `disabled` and restores validity.
      bio.disabled = false;
      const hostEnabled = {
        hasDisabledAttr: bio.hasAttribute('disabled'),
        isDisabled: bio.isDisabled,
        tooShort: bio.validity.tooShort,
      };

      return {
        baseObserved: baseCtor.observedAttributes,
        subObserved: ctor.observedAttributes,
        shortInvalid,
        hostDisabled,
        hostEnabled,
      };
    });

    expect(result.baseObserved).toEqual(['disabled']);
    expect(result.subObserved).toEqual(
      expect.arrayContaining(['disabled', 'name', 'value', 'required', 'min-length']),
    );
    expect(result.shortInvalid).toEqual({
      minLength: '5',
      value: 'hi',
      tooShort: true,
      message: 'Must be at least 5 characters.',
    });
    expect(result.hostDisabled).toEqual({
      disabled: true,
      isDisabled: true,
      innerDisabled: true,
      valid: true,
      inFormData: false,
    });
    expect(result.hostEnabled).toEqual({
      hasDisabledAttr: false,
      isDisabled: false,
      tooShort: true,
    });
  });

  test('handles disabled writes on unhydrated lazy field, reconnect from disabled fieldset, and canceled invalid events in Chromium', async ({ page }) => {
    const result = await page.evaluate(async () => {
      // 1. Pre-hydration disabled = true on a connected lazy field clears custom validity immediately.
      const lazyFieldset = document.getElementById('lazy-fieldset') as HTMLFieldSetElement;
      const lazyForm = document.getElementById('lazy-form') as HTMLFormElement;
      const lazy = document.getElementById('lazy-input') as FieldHandle;
      lazyFieldset.disabled = false;
      lazy.setCustomValidity('Lazy error');
      const lazyInvalidBeforeDisable = {
        hydrated: lazy.hasAttribute('data-hydrated'),
        formValid: lazyForm.checkValidity(),
        fieldValid: lazy.validity.valid,
      };
      lazy.disabled = true;
      const lazyDisabledBeforeHydration = {
        hasDisabledAttr: lazy.hasAttribute('disabled'),
        isDisabled: lazy.isDisabled,
        formValid: lazyForm.checkValidity(),
        fieldValid: lazy.validity.valid,
      };
      lazy.disabled = false;
      const lazyReenabledBeforeHydration = {
        hasDisabledAttr: lazy.hasAttribute('disabled'),
        fieldValid: lazy.validity.valid,
        message: lazy.validationMessage,
      };
      lazy.setCustomValidity('');

      // 2. Removing a control from a disabled fieldset (reaching $destroy) and reinserting into an enabled form
      // delivers $syncFormDisabled(false) and restores FormData participation.
      const mainForm = document.getElementById('main-form') as HTMLFormElement;
      const locked = document.getElementById('locked') as FieldHandle;
      const lockedSyncBefore = locked.syncLog.length;
      locked.remove();
      await new Promise<void>(resolve => queueMicrotask(resolve));
      mainForm.appendChild(locked);
      const afterMoveToEnabled = {
        isDisabled: locked.isDisabled,
        innerDisabled: locked.inputEl?.disabled,
        inFormData: new FormData(mainForm).get('locked'),
        newSyncs: locked.syncLog.slice(lockedSyncBefore),
      };

      // 3. Canceled invalid event suppresses delegated inner reportValidity().
      const username = document.getElementById('username') as FieldHandle;
      username.setCustomValidity('Blocked by app');
      let innerReportCalls = 0;
      const origReport = username.inputEl!.reportValidity;
      username.inputEl!.reportValidity = () => {
        innerReportCalls++;
        return origReport.call(username.inputEl!);
      };
      const cancel = (e: Event) => e.preventDefault();
      username.addEventListener('invalid', cancel);
      const reportCanceled = username.reportValidity();
      username.removeEventListener('invalid', cancel);

      // 4. Silent checkValidity() while focused does not delegate popup.
      username.inputEl!.focus();
      const checkFocused = username.checkValidity();
      await new Promise(resolve => setTimeout(resolve, 20));
      const reportCallsAfterSilentChecks = innerReportCalls;

      // 5. Uncanceled reportValidity() delegates popup cleanly.
      const reportUncanceled = username.reportValidity();
      const reportCallsAfterUncanceled = innerReportCalls;
      username.inputEl!.reportValidity = origReport;
      username.setCustomValidity('');

      return {
        lazyInvalidBeforeDisable,
        lazyDisabledBeforeHydration,
        lazyReenabledBeforeHydration,
        afterMoveToEnabled,
        reportCanceled,
        checkFocused,
        reportCallsAfterSilentChecks,
        reportUncanceled,
        reportCallsAfterUncanceled,
      };
    });

    expect(result.lazyInvalidBeforeDisable).toEqual({
      hydrated: false,
      formValid: false,
      fieldValid: false,
    });
    expect(result.lazyDisabledBeforeHydration).toEqual({
      hasDisabledAttr: true,
      isDisabled: true,
      formValid: true,
      fieldValid: true,
    });
    expect(result.lazyReenabledBeforeHydration).toEqual({
      hasDisabledAttr: false,
      fieldValid: false,
      message: 'Lazy error',
    });
    expect(result.afterMoveToEnabled).toEqual({
      isDisabled: false,
      innerDisabled: false,
      inFormData: 'secret',
      newSyncs: [{ disabled: false, refReady: true }],
    });
    expect(result.reportCanceled).toBe(false);
    expect(result.checkFocused).toBe(false);
    expect(result.reportCallsAfterSilentChecks).toBe(0);
    expect(result.reportUncanceled).toBe(false);
    expect(result.reportCallsAfterUncanceled).toBe(1);
  });
});
