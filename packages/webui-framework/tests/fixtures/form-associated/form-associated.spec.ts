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

  test('delegates focused form.reportValidity(), form.requestSubmit(), and submit click without spurious focus events', async ({ page }) => {
    const cdp = await page.context().newCDPSession(page);
    const getAlerts = async () => {
      const { nodes } = await cdp.send('Accessibility.getFullAXTree');
      return nodes
        .filter((node) => !node.ignored && node.role?.value === 'alert')
        .map((node) => ({
          name: node.name?.value?.trim() ?? '',
          live: node.properties?.find((prop) => prop.name === 'live')?.value.value ?? '',
        }));
    };

    try {
      // Programmatic form.reportValidity() and form.requestSubmit() while already focused.
      for (const method of ['reportValidity', 'requestSubmit'] as const) {
        await page.locator('#reset-btn').focus();
        await page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = '';
          username.setCustomValidity('');
        });
        const input = page.locator('#username').locator('.control');
        await input.focus();

        const result = await page.evaluate(async (methodName) => {
          const form = document.getElementById('main-form') as HTMLFormElement;
          const username = document.getElementById('username') as FieldHandle;
          const inner = username.inputEl!;
          const hostEvents: string[] = [];
          const innerEvents: string[] = [];
          const recordHost = (e: Event) => hostEvents.push(e.type);
          const recordInner = (e: Event) => innerEvents.push(e.type);
          for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
            username.addEventListener(type, recordHost);
            inner.addEventListener(type, recordInner);
          }

          let innerReportCalls = 0;
          const origReport = inner.reportValidity;
          inner.reportValidity = () => {
            innerReportCalls++;
            return origReport.call(inner);
          };

          const scrollBefore = window.scrollY;
          const initialChildren = username.shadowRoot?.children.length ?? -1;
          form[methodName]();
          await new Promise(resolve => setTimeout(resolve, 20));

          inner.reportValidity = origReport;
          for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
            username.removeEventListener(type, recordHost);
            inner.removeEventListener(type, recordInner);
          }

          return {
            hostEvents,
            innerEvents,
            innerReportCalls,
            scrollDelta: window.scrollY - scrollBefore,
            stillFocused: username.shadowRoot?.activeElement === inner,
            shadowChildDelta: (username.shadowRoot?.children.length ?? -1) - initialChildren,
          };
        }, method);

        expect(result).toEqual({
          hostEvents: [],
          innerEvents: [],
          innerReportCalls: 1,
          scrollDelta: 0,
          stillFocused: true,
          shadowChildDelta: 0,
        });
        await expect.poll(getAlerts).toEqual([
          { name: 'Please fill out this field.', live: 'assertive' },
        ]);
      }

      // Custom validity message while focused on non-empty input preserves selection range.
      await page.locator('#reset-btn').focus();
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        username.value = 'ada';
        username.setCustomValidity('Username is taken.');
      });
      await page.locator('#username').locator('.control').focus();
      const customResult = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const inner = username.inputEl!;
        inner.setSelectionRange(1, 2);
        const hostEvents: string[] = [];
        const recordHost = (e: Event) => hostEvents.push(e.type);
        for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
          username.addEventListener(type, recordHost);
        }
        form.reportValidity();
        await new Promise(resolve => setTimeout(resolve, 20));
        for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
          username.removeEventListener(type, recordHost);
        }
        return {
          hostEvents,
          selection: [inner.selectionStart, inner.selectionEnd],
          stillFocused: username.shadowRoot?.activeElement === inner,
        };
      });
      expect(customResult).toEqual({
        hostEvents: [],
        selection: [1, 2],
        stillFocused: true,
      });
      await expect.poll(getAlerts).toEqual([
        { name: 'Username is taken.', live: 'assertive' },
      ]);

      // Real mouse click on submit button while input keeps focus (mousedown.preventDefault(),
      // matching macOS button-click focus behavior where microtasks drain before Blink focuses anchor).
      await page.locator('#reset-btn').focus();
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        username.setCustomValidity('');
        username.value = '';
        const submit = document.getElementById('submit-btn')!;
        const keepFocus = (e: Event) => e.preventDefault();
        submit.addEventListener('mousedown', keepFocus, { once: true });
      });
      await page.locator('#username').locator('.control').focus();
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        const seen: string[] = [];
        (window as unknown as { __submitHostBlur: string[] }).__submitHostBlur = seen;
        const rec = (e: Event) => seen.push(e.type);
        username.addEventListener('blur', rec);
        username.addEventListener('focusout', rec);
        (window as unknown as { __cleanupSubmitBlur: () => void }).__cleanupSubmitBlur = () => {
          username.removeEventListener('blur', rec);
          username.removeEventListener('focusout', rec);
        };
      });
      await page.locator('#submit-btn').click();
      await expect.poll(getAlerts).toEqual([
        { name: 'Please fill out this field.', live: 'assertive' },
      ]);
      const clickResult = await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        (window as unknown as { __cleanupSubmitBlur: () => void }).__cleanupSubmitBlur();
        return {
          hostBlur: (window as unknown as { __submitHostBlur: string[] }).__submitHostBlur,
          stillFocused: username.shadowRoot?.activeElement === username.inputEl,
          probeCount: username.shadowRoot?.querySelectorAll('span').length ?? -1,
        };
      });
      expect(clickResult).toEqual({
        hostBlur: [],
        stillFocused: true,
        probeCount: 0,
      });

      // Synchronous form.checkValidity() immediately followed by form.reportValidity() while focused.
      await page.locator('#reset-btn').focus();
      await page.locator('#username').locator('.control').focus();
      const seqResult = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const checkOk = form.checkValidity();
        const reportOk = form.reportValidity();
        await new Promise(resolve => setTimeout(resolve, 20));
        return {
          checkOk,
          reportOk,
          stillFocused: username.shadowRoot?.activeElement === username.inputEl,
          probeCount: username.shadowRoot?.querySelectorAll('span').length ?? -1,
        };
      });
      expect(seqResult).toEqual({
        checkOk: false,
        reportOk: false,
        stillFocused: true,
        probeCount: 0,
      });
      await expect.poll(getAlerts).toEqual([
        { name: 'Please fill out this field.', live: 'assertive' },
      ]);
    } finally {
      await cdp.detach();
    }
  });

  test('keeps silent form.checkValidity() quiet whether unfocused or already focused', async ({ page }) => {
    const cdp = await page.context().newCDPSession(page);
    const getAlerts = async () => {
      const { nodes } = await cdp.send('Accessibility.getFullAXTree');
      return nodes
        .filter((node) => !node.ignored && node.role?.value === 'alert')
        .map((node) => node.name?.value?.trim() ?? '');
    };

    try {
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        username.value = '';
      });

      // 1. Unfocused form.checkValidity().
      await page.locator('#reset-btn').focus();
      const unfocused = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const inner = username.inputEl!;
        let innerReportCalls = 0;
        const origReport = inner.reportValidity;
        inner.reportValidity = () => {
          innerReportCalls++;
          return origReport.call(inner);
        };
        const ok = form.checkValidity();
        await new Promise(resolve => setTimeout(resolve, 30));
        inner.reportValidity = origReport;
        return {
          ok,
          innerReportCalls,
          activeId: document.activeElement?.id,
        };
      });
      expect(unfocused).toEqual({
        ok: false,
        innerReportCalls: 0,
        activeId: 'reset-btn',
      });
      expect(await getAlerts()).toEqual([]);

      // 2. Focused form.checkValidity().
      await page.locator('#username').locator('.control').focus();
      const focused = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const inner = username.inputEl!;
        const hostEvents: string[] = [];
        const innerEvents: string[] = [];
        const recordHost = (e: Event) => hostEvents.push(e.type);
        const recordInner = (e: Event) => innerEvents.push(e.type);
        for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
          username.addEventListener(type, recordHost);
          inner.addEventListener(type, recordInner);
        }
        let innerReportCalls = 0;
        const origReport = inner.reportValidity;
        inner.reportValidity = () => {
          innerReportCalls++;
          return origReport.call(inner);
        };
        const ok = form.checkValidity();
        await new Promise(resolve => setTimeout(resolve, 30));
        inner.reportValidity = origReport;
        for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
          username.removeEventListener(type, recordHost);
          inner.removeEventListener(type, recordInner);
        }
        return {
          ok,
          innerReportCalls,
          hostEvents,
          innerEvents,
          stillFocused: username.shadowRoot?.activeElement === inner,
          probeCount: username.shadowRoot?.querySelectorAll('span').length ?? -1,
        };
      });
      expect(focused).toEqual({
        ok: false,
        innerReportCalls: 0,
        hostEvents: [],
        innerEvents: [],
        stillFocused: true,
        probeCount: 0,
      });
      expect(await getAlerts()).toEqual([]);
    } finally {
      await cdp.detach();
    }
  });

  test('preserves multi-field validation ordering and invalid preventDefault across focused and unfocused controls', async ({ page }) => {
    const cdp = await page.context().newCDPSession(page);
    const getAlerts = async () => {
      const { nodes } = await cdp.send('Accessibility.getFullAXTree');
      return nodes
        .filter((node) => !node.ignored && node.role?.value === 'alert')
        .map((node) => node.name?.value?.trim() ?? '');
    };

    try {
      // Make both #username (1st) and #bio (2nd) invalid.
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        const bio = document.getElementById('bio') as FieldHandle;
        username.value = '';
        bio.value = 'hi';
      });

      // 1. Focus 2nd field (#bio) -> form.reportValidity() must move focus to 1st (#username),
      // show #username's alert, let #bio's real blur/focusout fire, and never report on #bio.
      await page.locator('#bio').locator('.control').focus();
      const firstWins = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const bio = document.getElementById('bio') as FieldHandle;
        const bioHostEvents: string[] = [];
        const recordBio = (e: Event) => bioHostEvents.push(e.type);
        bio.addEventListener('blur', recordBio);
        bio.addEventListener('focusout', recordBio);

        let userReports = 0;
        let bioReports = 0;
        const origUser = username.inputEl!.reportValidity;
        const origBio = bio.inputEl!.reportValidity;
        username.inputEl!.reportValidity = () => { userReports++; return origUser.call(username.inputEl!); };
        bio.inputEl!.reportValidity = () => { bioReports++; return origBio.call(bio.inputEl!); };

        form.reportValidity();
        await new Promise(resolve => setTimeout(resolve, 20));

        username.inputEl!.reportValidity = origUser;
        bio.inputEl!.reportValidity = origBio;
        bio.removeEventListener('blur', recordBio);
        bio.removeEventListener('focusout', recordBio);
        return {
          userReports,
          bioReports,
          userFocused: username.shadowRoot?.activeElement === username.inputEl,
          bioHostEvents,
          bioProbeCount: bio.shadowRoot?.querySelectorAll('span').length ?? -1,
        };
      });
      expect(firstWins).toEqual({
        userReports: 1,
        bioReports: 0,
        userFocused: true,
        bioHostEvents: ['blur', 'focusout'],
        bioProbeCount: 0,
      });
      await expect.poll(getAlerts).toEqual(['Please fill out this field.']);

      // 2. Focus 1st field (#username) -> form.reportValidity() keeps focus in #username with 0 host blur/focusout.
      await page.locator('#reset-btn').focus();
      await page.locator('#username').locator('.control').focus();
      const focusedFirst = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const bio = document.getElementById('bio') as FieldHandle;
        const userHostEvents: string[] = [];
        const recordUser = (e: Event) => userHostEvents.push(e.type);
        username.addEventListener('blur', recordUser);
        username.addEventListener('focusout', recordUser);

        let userReports = 0;
        let bioReports = 0;
        const origUser = username.inputEl!.reportValidity;
        const origBio = bio.inputEl!.reportValidity;
        username.inputEl!.reportValidity = () => { userReports++; return origUser.call(username.inputEl!); };
        bio.inputEl!.reportValidity = () => { bioReports++; return origBio.call(bio.inputEl!); };

        form.reportValidity();
        await new Promise(resolve => setTimeout(resolve, 20));

        username.inputEl!.reportValidity = origUser;
        bio.inputEl!.reportValidity = origBio;
        username.removeEventListener('blur', recordUser);
        username.removeEventListener('focusout', recordUser);
        return {
          userReports,
          bioReports,
          userFocused: username.shadowRoot?.activeElement === username.inputEl,
          userHostEvents,
        };
      });
      expect(focusedFirst).toEqual({
        userReports: 1,
        bioReports: 0,
        userFocused: true,
        userHostEvents: [],
      });
      await expect.poll(getAlerts).toEqual(['Please fill out this field.']);

      // 3. Cancel invalid on 1st field (#username) while 2nd (#bio) is focused -> #bio becomes first unhandled and shows alert.
      await page.locator('#bio').locator('.control').focus();
      const secondAfterPrevented = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const bio = document.getElementById('bio') as FieldHandle;
        const cancelUser = (e: Event) => e.preventDefault();
        username.addEventListener('invalid', cancelUser);
        const bioHostEvents: string[] = [];
        const recordBio = (e: Event) => bioHostEvents.push(e.type);
        bio.addEventListener('blur', recordBio);
        bio.addEventListener('focusout', recordBio);

        let userReports = 0;
        let bioReports = 0;
        const origUser = username.inputEl!.reportValidity;
        const origBio = bio.inputEl!.reportValidity;
        username.inputEl!.reportValidity = () => { userReports++; return origUser.call(username.inputEl!); };
        bio.inputEl!.reportValidity = () => { bioReports++; return origBio.call(bio.inputEl!); };

        form.reportValidity();
        await new Promise(resolve => setTimeout(resolve, 20));

        username.removeEventListener('invalid', cancelUser);
        username.inputEl!.reportValidity = origUser;
        bio.inputEl!.reportValidity = origBio;
        bio.removeEventListener('blur', recordBio);
        bio.removeEventListener('focusout', recordBio);
        return {
          userReports,
          bioReports,
          bioFocused: bio.shadowRoot?.activeElement === bio.inputEl,
          bioHostEvents,
        };
      });
      expect(secondAfterPrevented).toEqual({
        userReports: 0,
        bioReports: 1,
        bioFocused: true,
        bioHostEvents: [],
      });
      await expect.poll(getAlerts).toEqual(['Must be at least 3 characters.']);

      // 4. Cancel invalid on BOTH fields while focused -> 0 alerts, 0 reports, 0 host blur/focusout.
      await page.locator('#reset-btn').focus();
      await page.locator('#username').locator('.control').focus();
      const allPrevented = await page.evaluate(async () => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        const bio = document.getElementById('bio') as FieldHandle;
        const cancel = (e: Event) => e.preventDefault();
        username.addEventListener('invalid', cancel);
        bio.addEventListener('invalid', cancel);
        const hostEvents: string[] = [];
        const rec = (e: Event) => hostEvents.push(e.type);
        username.addEventListener('blur', rec);
        username.addEventListener('focusout', rec);

        let reports = 0;
        const origUser = username.inputEl!.reportValidity;
        const origBio = bio.inputEl!.reportValidity;
        username.inputEl!.reportValidity = () => { reports++; return origUser.call(username.inputEl!); };
        bio.inputEl!.reportValidity = () => { reports++; return origBio.call(bio.inputEl!); };

        form.reportValidity();
        form.requestSubmit();
        await new Promise(resolve => setTimeout(resolve, 30));

        username.removeEventListener('invalid', cancel);
        bio.removeEventListener('invalid', cancel);
        username.removeEventListener('blur', rec);
        username.removeEventListener('focusout', rec);
        username.inputEl!.reportValidity = origUser;
        bio.inputEl!.reportValidity = origBio;
        return {
          reports,
          hostEvents,
          stillFocused: username.shadowRoot?.activeElement === username.inputEl,
          probeCount: username.shadowRoot?.querySelectorAll('span').length ?? -1,
        };
      });
      expect(allPrevented).toEqual({
        reports: 0,
        hostEvents: [],
        stillFocused: true,
        probeCount: 0,
      });
      expect(await getAlerts()).toEqual([]);
    } finally {
      await cdp.detach();
    }
  });

  test('reliably surfaces Chromium role="alert" AX node across repeated unfocused, focused, and direct validation cycles', async ({ page }) => {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Accessibility.enable');

    const getAlerts = async () => {
      const { nodes } = await cdp.send('Accessibility.getFullAXTree');
      return nodes
        .filter((node) => !node.ignored && node.role?.value === 'alert')
        .map((node) => ({
          name: node.name?.value?.trim() ?? '',
          live: node.properties?.find((prop) => prop.name === 'live')?.value.value ?? '',
        }));
    };

    try {
      // Pre-warm AXTree so Blink's AXObjectCacheImpl is active before validation runs.
      expect(await getAlerts()).toEqual([]);

      const cycles = 15;
      const runRepeated = async (
        label: string,
        setup: () => Promise<void>,
        trigger: () => Promise<void>,
        expectedMessage: string,
        verifyFocusEvents = false,
      ) => {
        for (let i = 0; i < cycles; i++) {
          // Reset state and dismiss any previous popup cleanly before each cycle.
          await page.locator('#reset-btn').focus();
          await page.evaluate(() => {
            const username = document.getElementById('username') as FieldHandle;
            username.value = 'valid';
            username.setCustomValidity('');
          });
          await setup();
          // Ensure AXTree snapshot is current immediately before triggering.
          await cdp.send('Accessibility.getFullAXTree');

          if (verifyFocusEvents) {
            await page.evaluate(() => {
              const username = document.getElementById('username') as FieldHandle;
              const events: string[] = [];
              (window as unknown as { __axFocusEvents: string[] }).__axFocusEvents = events;
              const rec = (e: Event) => events.push(e.type);
              for (const t of ['blur', 'focusout', 'focus', 'focusin']) {
                username.addEventListener(t, rec);
              }
              (window as unknown as { __axCleanup: () => void }).__axCleanup = () => {
                for (const t of ['blur', 'focusout', 'focus', 'focusin']) {
                  username.removeEventListener(t, rec);
                }
              };
            });
          }

          await trigger();

          // Because popup reporting runs via queueMicrotask() and dismisses Blink's silent
          // FACE bubble before control.reportValidity(), the role="alert" AX node must be
          // present immediately without macrotask polling or retries.
          const alerts = await getAlerts();
          expect(alerts, `${label} cycle ${i + 1}/${cycles}`).toEqual([
            { name: expectedMessage, live: 'assertive' },
          ]);

          const postState = await page.evaluate((checkFocus) => {
            const username = document.getElementById('username') as FieldHandle;
            let focusEvents: string[] = [];
            if (checkFocus) {
              (window as unknown as { __axCleanup: () => void }).__axCleanup();
              focusEvents = (window as unknown as { __axFocusEvents: string[] }).__axFocusEvents;
            }
            return {
              valid: username.validity.valid,
              message: username.validationMessage,
              focused: username.shadowRoot?.activeElement === username.inputEl,
              probeCount: username.shadowRoot?.querySelectorAll('span').length ?? -1,
              focusEvents,
            };
          }, verifyFocusEvents);

          expect(postState, `${label} state cycle ${i + 1}/${cycles}`).toEqual({
            valid: false,
            message: expectedMessage,
            focused: true,
            probeCount: 0,
            focusEvents: [],
          });
        }
      };

      // 1. Unfocused form.requestSubmit()
      await runRepeated(
        'unfocused form.requestSubmit()',
        () => page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = '';
        }),
        () => page.evaluate(() => { (document.getElementById('main-form') as HTMLFormElement).requestSubmit(); }),
        'Please fill out this field.',
      );

      // 2. Unfocused form.reportValidity()
      await runRepeated(
        'unfocused form.reportValidity()',
        () => page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = '';
        }),
        () => page.evaluate(() => { (document.getElementById('main-form') as HTMLFormElement).reportValidity(); }),
        'Please fill out this field.',
      );

      // 3. Unfocused real submit button click (empty JS stack)
      await runRepeated(
        'unfocused submit click',
        () => page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = '';
        }),
        () => page.locator('#submit-btn').click(),
        'Please fill out this field.',
      );

      // 4. Already-focused form.requestSubmit() (0 spurious host focus/blur events)
      await runRepeated(
        'focused form.requestSubmit()',
        async () => {
          await page.evaluate(() => {
            const username = document.getElementById('username') as FieldHandle;
            username.value = '';
          });
          await page.locator('#username').locator('.control').focus();
        },
        () => page.evaluate(() => { (document.getElementById('main-form') as HTMLFormElement).requestSubmit(); }),
        'Please fill out this field.',
        true,
      );

      // 5. Already-focused submit click with mousedown.preventDefault() (macOS behavior)
      await runRepeated(
        'focused submit click (mousedown prevented)',
        async () => {
          await page.evaluate(() => {
            const username = document.getElementById('username') as FieldHandle;
            username.value = '';
            const submit = document.getElementById('submit-btn')!;
            submit.addEventListener('mousedown', (e) => e.preventDefault(), { once: true });
          });
          await page.locator('#username').locator('.control').focus();
        },
        () => page.locator('#submit-btn').click(),
        'Please fill out this field.',
        true,
      );

      // 6. Direct host.reportValidity() with custom validity message (unfocused & focused)
      await runRepeated(
        'unfocused host.reportValidity() custom validity',
        () => page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = 'ada';
          username.setCustomValidity('Username is already taken.');
        }),
        () => page.evaluate(() => { (document.getElementById('username') as FieldHandle).reportValidity(); }),
        'Username is already taken.',
      );

      await runRepeated(
        'focused host.reportValidity() custom validity',
        async () => {
          await page.evaluate(() => {
            const username = document.getElementById('username') as FieldHandle;
            username.value = 'ada';
            username.setCustomValidity('Username is already taken.');
          });
          await page.locator('#username').locator('.control').focus();
        },
        () => page.evaluate(() => { (document.getElementById('username') as FieldHandle).reportValidity(); }),
        'Username is already taken.',
        true,
      );

      // 7. Native invalid control + host setCustomValidity override, then clearing custom validity
      // restores native constraint alert cleanly.
      await runRepeated(
        'unfocused form.requestSubmit() custom override over native required',
        () => page.evaluate(() => {
          const username = document.getElementById('username') as FieldHandle;
          username.value = '';
          username.setCustomValidity('Custom required override.');
        }),
        () => page.evaluate(() => { (document.getElementById('main-form') as HTMLFormElement).requestSubmit(); }),
        'Custom required override.',
      );

      await page.locator('#reset-btn').focus();
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        username.value = '';
        username.setCustomValidity('Custom required override.');
        (document.getElementById('main-form') as HTMLFormElement).requestSubmit();
      });
      expect(await getAlerts()).toEqual([
        { name: 'Custom required override.', live: 'assertive' },
      ]);
      await page.locator('#reset-btn').focus();
      await page.evaluate(() => {
        const username = document.getElementById('username') as FieldHandle;
        username.setCustomValidity('');
        (document.getElementById('main-form') as HTMLFormElement).requestSubmit();
      });
      expect(await getAlerts()).toEqual([
        { name: 'Please fill out this field.', live: 'assertive' },
      ]);

      // 8. Synchronous inner control `invalid` listeners still observe form.checkValidity() === false
      // and cannot submit the invalid form while the FACE bubble is toggled.
      await page.locator('#reset-btn').focus();
      const innerListenerCheck = await page.evaluate(() => {
        const form = document.getElementById('main-form') as HTMLFormElement;
        const username = document.getElementById('username') as FieldHandle;
        username.value = '';
        username.setCustomValidity('');
        let formValidInInnerInvalid: boolean | undefined;
        let submitFired = 0;
        const onSubmit = (e: Event) => {
          e.preventDefault();
          submitFired++;
        };
        const onInnerInvalid = () => {
          formValidInInnerInvalid = form.checkValidity();
          form.requestSubmit();
        };
        form.addEventListener('submit', onSubmit);
        username.inputEl!.addEventListener('invalid', onInnerInvalid, { once: true });
        username.reportValidity();
        form.removeEventListener('submit', onSubmit);
        return { formValidInInnerInvalid, submitFired, hostValid: username.validity.valid };
      });
      expect(innerListenerCheck).toEqual({
        formValidInInnerInvalid: false,
        submitFired: 0,
        hostValid: false,
      });
      expect(await getAlerts()).toEqual([
        { name: 'Please fill out this field.', live: 'assertive' },
      ]);
    } finally {
      await cdp.detach();
    }
  });
});
