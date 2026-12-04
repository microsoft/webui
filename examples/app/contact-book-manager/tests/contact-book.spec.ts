// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * End-to-end tests for the Contact Book Manager app.
 *
 * Tests SSR rendering, client-side navigation, and visual regression.
 * The app uses WebUI Framework components with nested Shadow DOM boundaries.
 */

import { test, expect, type Page } from '@playwright/test';

function bootstrapStateFromHtml(html: string): Record<string, unknown> {
  const match = html.match(
    /<script[^>]+id=["']webui-data["'][^>]*>(.*?)<\/script>/s,
  );
  if (!match?.[1]) throw new Error('#webui-data bootstrap block missing');
  return (JSON.parse(match[1]) as { state?: Record<string, unknown> }).state ?? {};
}

async function expectSidebarGroupsStable(page: Page): Promise<void> {
  await expect(page.locator('cb-sidebar [data-nav="Dashboard"]')).toHaveCount(1);
  await expect(page.locator('cb-sidebar [data-nav="All Contacts"]')).toHaveCount(1);
  await expect(page.locator('cb-sidebar [data-nav="Favorites"]')).toHaveCount(1);
  await expect(page.locator('cb-sidebar .nav-item-group')).toHaveCount(4);
  await expect(page.locator('cb-sidebar .nav-item-group .nav-label')).toHaveText([
    'Work',
    'Family',
    'Friends',
    'Other',
  ]);
}

async function expectActiveSidebarNav(page: Page, nav: string): Promise<void> {
  const active = page.locator('cb-sidebar [data-active]');
  await expect(active).toHaveCount(1);
  await expect(active).toHaveAttribute('data-nav', nav);
}

async function expectContactDetailFieldsStable(page: Page): Promise<void> {
  await expect(page.locator('cb-contact-detail .detail-field').filter({ hasText: 'Address' }))
    .toContainText('123 Innovation Dr, Seattle, WA 98101');
  await expect(page.locator('cb-contact-detail .detail-field').filter({ hasText: 'Notes' }))
    .toContainText('Met at the tech conference in Seattle');
}

// ── SSR Tests (direct page loads) ────────────────────────────────

test.describe('SSR pages', () => {
  test('dashboard renders with stats', async ({ page }) => {
    const response = await page.goto('/');
    if (!response) throw new Error('dashboard navigation returned no response');
    const bootstrapState = bootstrapStateFromHtml(await response.text());
    expect(Object.keys(bootstrapState).sort()).toEqual(['mode', 'totalFavorites']);
    expect(bootstrapState['mode']).toBe('web');
    await expect(page.locator('cb-page-dashboard .page-title')).toHaveText('Dashboard');
    // Stat cards
    await expect(page.locator('cb-page-dashboard .stat-label').filter({ hasText: 'Total Contacts' })).toBeVisible();
    await expect(page.locator('cb-page-dashboard .stat-label').filter({ hasText: 'Favorites' })).toBeVisible();
    await expect(page.locator('cb-page-dashboard .stat-label').filter({ hasText: 'Groups' })).toBeVisible();
    // Recent contacts section
    await expect(page.locator('cb-page-dashboard .section-title')).toContainText('Recent Contacts');
    await expect(page.locator('cb-page-dashboard cb-contact-card').first()).toBeVisible();
  });

  test('dashboard installs active route styles once per CSS tree', async ({ page }) => {
    const stylesheetRequests = new Map<string, number>();
    await page.route('**/*.css', async (route) => {
      const path = new URL(route.request().url()).pathname;
      stylesheetRequests.set(path, (stylesheetRequests.get(path) ?? 0) + 1);
      const response = await route.fetch();
      await route.fulfill({
        response,
        headers: { ...response.headers(), 'cache-control': 'no-store' },
      });
    });

    try {
      await page.goto('/');
      await expect(page.locator('cb-app')).toHaveJSProperty('$ready', true);
      const resources = await page.locator('cb-app').evaluate((host) => {
        const root = host.shadowRoot;
        if (!root) throw new Error('cb-app ShadowRoot missing');
        const roots: Array<{ name: string; resources: string[] }> = [];
        const visit = (cssRoot: Document | ShadowRoot, name: string): void => {
          roots.push({
            name,
            resources: Array.from(
              cssRoot.querySelectorAll<HTMLElement>('[data-webui-resource]'),
              element => element.dataset.webuiResource ?? '',
            ),
          });
          for (const element of cssRoot.querySelectorAll<HTMLElement>('*')) {
            if (element.shadowRoot) visit(element.shadowRoot, element.localName);
          }
        };
        visit(root, 'cb-app');
        const route = root.querySelector('webui-route[active]');
        if (!route) throw new Error('active dashboard route missing');
        return { roots };
      });

      expect(stylesheetRequests.has('/cb-contact-form.css')).toBe(false);
      expect(stylesheetRequests.has('/cb-contact-detail.css')).toBe(false);
      const initialDashboardRequests = stylesheetRequests.get('/cb-page-dashboard.css') ?? 0;
      expect(initialDashboardRequests).toBe(1);
      expect(stylesheetRequests.get('/cb-contact-card.css')).toBe(5);
      expect(resources.roots).toEqual(expect.arrayContaining([
        { name: 'cb-app', resources: ['cb-app'] },
        { name: 'cb-header', resources: ['cb-header'] },
        { name: 'cb-sidebar', resources: ['cb-sidebar'] },
        { name: 'cb-page-dashboard', resources: ['cb-page-dashboard'] },
      ]));
      const cardRoots = resources.roots.filter(({ name }) => name === 'cb-contact-card');
      expect(cardRoots).toHaveLength(5);
      expect(cardRoots.every(({ resources: installed }) =>
        installed.length === 1 && installed[0] === 'cb-contact-card')).toBe(true);
      expect(resources.roots.every(({ resources: installed }) =>
        new Set(installed).size === installed.length)).toBe(true);

      await page.locator('cb-sidebar').getByRole('link', { name: 'All Contacts' }).click();
      await expect(page.locator('cb-page-contacts .page-title')).toHaveText('All Contacts');
      await page.locator('cb-sidebar').getByRole('link', { name: 'Dashboard' }).click();
      await expect(page.locator('cb-page-dashboard .section-title')).toContainText('Recent Contacts');
      await expect(page.locator('cb-page-dashboard cb-contact-card .card').first())
        .toHaveCSS('display', 'flex');
      expect(stylesheetRequests.get('/cb-page-dashboard.css')).toBe(initialDashboardRequests + 1);
    } finally {
      await page.unrouteAll({ behavior: 'wait' });
    }
  });

});

test.describe('SSR without JavaScript', () => {
  test.use({ javaScriptEnabled: false });

  test('dashboard styles are available inside its ShadowRoot', async ({ page }) => {
    await page.goto('/');

    const card = page.locator('cb-page-dashboard cb-contact-card .card').first();
    await expect(card).toBeVisible();
    await expect(card).toHaveCSS('display', 'flex');
    await expect(card).toHaveCSS('align-items', 'center');
  });

  test('edit contact form renders saved notes without JavaScript', async ({ page, request }) => {
    await request.put('/api/contacts/1', {
      data: { notes: 'Met at the tech conference in Seattle' },
    });
    await page.goto('/contacts/1/edit');

    const notes = page.locator('cb-contact-form textarea[name="notes"]');
    await expect(notes).toHaveValue('Met at the tech conference in Seattle');
    await expect(notes).not.toHaveAttribute('value');
  });
});

// ── Navigation tests ──────────────────────────────────────────────

test.describe('client-side navigation', () => {
  test('HTML-only components use dormant static hosts and soft navigation', async ({ page }) => {
    await page.goto('/contacts');

    await expect(page.locator('cb-page-contacts cb-contact-card')).toHaveCount(15);
    await expectSidebarGroupsStable(page);

    const autoDefined = await page.evaluate((tags) => {
      const results: boolean[] = [];
      for (let i = 0; i < tags.length; i++) {
        results.push(customElements.get(tags[i] ?? '') !== undefined);
      }
      return results;
    }, ['cb-sidebar', 'cb-page-contacts', 'cb-contact-card']);

    expect(autoDefined).toEqual([true, true, true]);

    await page.evaluate(() => {
      (window as Window & { navigationSentinel?: boolean }).navigationSentinel = true;
    });
    await page.locator('cb-sidebar').getByRole('link', { name: 'Work' }).click();
    await expect(page).toHaveURL('/groups/Work');
    await expect(page.locator('cb-page-group .page-title')).toContainText('Work');
    await expectActiveSidebarNav(page, 'Work');
    expect(await page.evaluate(
      () => (window as Window & { navigationSentinel?: boolean }).navigationSentinel,
    )).toBe(true);
  });

  test('sidebar groups do not duplicate across navigation', async ({ page }) => {
    await page.goto('/');
    await expectSidebarGroupsStable(page);

    await page.locator('cb-sidebar').getByRole('link', { name: /All Contacts/ }).click();
    await expect(page).toHaveURL('/contacts');
    await expectSidebarGroupsStable(page);

    await page.locator('cb-sidebar').getByRole('link', { name: /Favorites/ }).click();
    await expect(page).toHaveURL('/favorites');
    await expectSidebarGroupsStable(page);
  });

  test('sidebar active state updates across navigation', async ({ page }) => {
    await page.goto('/');
    await expectActiveSidebarNav(page, 'Dashboard');

    await page.locator('cb-sidebar').getByRole('link', { name: /Favorites/ }).click();
    await expect(page).toHaveURL('/favorites');
    await expect(page.locator('cb-page-favorites .page-title')).toHaveText('Favorites');
    await expectActiveSidebarNav(page, 'Favorites');

    await page.locator('cb-sidebar').getByRole('link', { name: 'Work' }).click();
    await expect(page).toHaveURL('/groups/Work');
    await expect(page.locator('cb-page-group .page-title')).toContainText('Work');
    await expectActiveSidebarNav(page, 'Work');

    await page.locator('cb-sidebar').getByRole('link', { name: /All Contacts/ }).click();
    await expect(page).toHaveURL('/contacts');
    await expect(page.locator('cb-page-contacts .page-title')).toHaveText('All Contacts');
    await expectActiveSidebarNav(page, 'All Contacts');
  });

  test('navigate contacts to contact detail via click', async ({ page }) => {
    await page.goto('/contacts');
    await expect(page.locator('cb-page-contacts .page-title')).toHaveText('All Contacts');

    await page.locator('cb-contact-card').first().click();
    await expect(page).toHaveURL(/\/contacts\/\d+/);
    await expect(page.locator('cb-contact-detail')).toBeVisible();
  });

  test('contact detail favorite action toggles state and sidebar count', async ({ page }) => {
    await page.goto('/contacts/1');

    const favoriteButton = page.locator('cb-contact-detail .favorite-btn');
    const favoritesCount = page.locator('cb-sidebar [data-nav="Favorites"] .nav-count');
    const initialPressed = await favoriteButton.getAttribute('aria-pressed');
    const initialCount = Number.parseInt((await favoritesCount.textContent()) ?? '', 10);

    expect(initialPressed === 'true' || initialPressed === 'false').toBe(true);
    expect(Number.isNaN(initialCount)).toBe(false);

    const toggledPressed = initialPressed === 'true' ? 'false' : 'true';
    const toggledCount = String(initialCount + (initialPressed === 'true' ? -1 : 1));
    const restoredCount = String(initialCount);

    await expect(page).toHaveURL('/contacts/1');
    await expect(favoriteButton).toHaveAttribute('aria-pressed', initialPressed!);
    await expect(favoritesCount).toHaveText(restoredCount);
    await expectSidebarGroupsStable(page);
    await expectContactDetailFieldsStable(page);

    await favoriteButton.click();
    await expect(page).toHaveURL('/contacts/1');
    await expect(favoriteButton).toHaveAttribute('aria-pressed', toggledPressed);
    await expect(favoritesCount).toHaveText(toggledCount);
    await expectSidebarGroupsStable(page);
    await expectContactDetailFieldsStable(page);

    await favoriteButton.click();
    await expect(favoriteButton).toHaveAttribute('aria-pressed', initialPressed!);
    await expect(favoritesCount).toHaveText(restoredCount);
    await expectSidebarGroupsStable(page);
    await expectContactDetailFieldsStable(page);
  });

  test('does not reload the document for scriptless route navigation', async ({ page }) => {
    await page.goto('/');
    await page.evaluate(() => { (window as any).__testMarker = Date.now(); });

    await page.locator('cb-sidebar').getByRole('link', { name: /All Contacts/ }).click();
    await expect(page.locator('cb-page-contacts .page-title')).toHaveText('All Contacts');

    await page.locator('cb-sidebar').getByRole('link', { name: /Favorites/ }).click();
    await expect(page.locator('cb-page-favorites .page-title')).toHaveText('Favorites');
    expect(await page.evaluate(() => (window as any).__testMarker)).toBeGreaterThan(0);
  });
});

// ── Regression: sidebar groups stable after contact edit (issue #177) ─

test.describe('contact edit does not corrupt sidebar groups', () => {
  test('editing a contact group from Work to Friends keeps sidebar labels stable', async ({ page, request }) => {
    // Ensure contact #1 starts in group "Work" (reset from any prior test run)
    await request.put('/api/contacts/1', { data: { group: 'Work' } });

    // Navigate to contact #1 (Sarah Chen, group: Work)
    await page.goto('/contacts/1');
    await expect(page.locator('cb-contact-detail')).toBeVisible();
    await expect(page.locator('cb-contact-detail .badge')).toHaveText('Work');

    // Verify sidebar groups before edit
    await expectSidebarGroupsStable(page);

    // Click edit
    await page.locator('cb-contact-detail .icon-edit').click();
    await expect(page).toHaveURL('/contacts/1/edit');
    await expect(page.locator('cb-contact-form .form-title')).toHaveText('Edit Contact');

    // Change group from Work to Friends
    const friendsLabel = page.locator('cb-contact-form .group-radio-label', { hasText: 'Friends' });
    await friendsLabel.click();

    // Save the contact
    await page.locator('cb-contact-form .save-btn').click();
    await expect(page).toHaveURL('/contacts/1');

    // Sidebar groups must remain in the same stable order
    await expectSidebarGroupsStable(page);

    // The contact detail now shows Friends group
    await expect(page.locator('cb-contact-detail .badge')).toHaveText('Friends');

    // Navigate to Work group — should still exist and be clickable
    await page.locator('cb-sidebar').getByRole('link', { name: 'Work' }).click();
    await expect(page).toHaveURL('/groups/Work');
    await expect(page.locator('cb-page-group .page-title')).toContainText('Work');

    // Restore contact back to Work for test isolation
    await page.goto('/contacts/1/edit');
    await page.locator('cb-contact-form .group-radio-label', { hasText: 'Work' }).click();
    await page.locator('cb-contact-form .save-btn').click();
    await expect(page).toHaveURL('/contacts/1');
    await expectSidebarGroupsStable(page);
  });
});

// ── Regression: native form bindings (issue #703) ────────────────

test.describe('contact form native bindings', () => {
  test('client-created form initializes saved notes and fields', async ({ page }) => {
    await page.goto('/contacts/add');
    await expect(page.locator('cb-contact-form')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-contact-form .form-title')).toHaveText('Add Contact');

    const result = await page.evaluate(async () => {
      const form = document.createElement('cb-contact-form') as HTMLElement & {
        firstName: string;
        notes: string;
        groups: string[];
        selectedGroup: string;
        $whenRendered(): Promise<void>;
      };
      form.firstName = 'Ada';
      form.notes = 'Existing saved note';
      form.groups = ['Work', 'Friends'];
      form.selectedGroup = 'Friends';
      document.body.append(form);
      await form.$whenRendered();

      const textarea = form.shadowRoot?.querySelector<HTMLTextAreaElement>('textarea[name="notes"]');
      const firstName = form.shadowRoot?.querySelector<HTMLInputElement>('input[name="firstName"]');
      const friendsRadio = form.shadowRoot?.querySelector<HTMLInputElement>('input[type="radio"][value="Friends"]');
      const snapshot = {
        model: form.notes,
        live: textarea?.value ?? null,
        attribute: textarea?.getAttribute('value') ?? null,
        firstName: firstName?.value ?? null,
        friendsChecked: friendsRadio?.checked ?? null,
      };
      form.remove();
      return snapshot;
    });

    expect(result).toEqual({
      model: 'Existing saved note',
      live: 'Existing saved note',
      attribute: null,
      firstName: 'Ada',
      friendsChecked: true,
    });
  });

  test('SSR and client-navigated edit forms display saved notes and reset dirty edits on contact change', async ({ page, request }) => {
    await request.put('/api/contacts/1', {
      data: {
        firstName: 'Sarah',
        group: 'Work',
        notes: 'Met at the tech conference in Seattle',
      },
    });

    // Direct SSR edit load
    await page.goto('/contacts/1/edit');
    await expect(page.locator('cb-contact-form')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-contact-form .form-title')).toHaveText('Edit Contact');
    await expect(page.locator('cb-contact-form textarea[name="notes"]'))
      .toHaveValue('Met at the tech conference in Seattle');
    await expect(page.locator('cb-contact-form input[name="firstName"]')).toHaveValue('Sarah');
    await expect(page.locator('cb-contact-form input[type="radio"][value="Work"]')).toBeChecked();

    // SPA navigation from detail to edit
    await page.goto('/contacts/1');
    await expect(page.locator('cb-app')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-contact-detail')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-contact-detail')).toBeVisible();
    await page.evaluate(() => {
      (window as Window & { __editNavSentinel?: boolean }).__editNavSentinel = true;
    });
    await page.locator('cb-contact-detail .icon-edit').click();
    await expect(page).toHaveURL('/contacts/1/edit');
    await expect(page.locator('cb-contact-form')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-contact-form textarea[name="notes"]'))
      .toHaveValue('Met at the tech conference in Seattle');
    expect(await page.evaluate(
      () => (window as Window & { __editNavSentinel?: boolean }).__editNavSentinel,
    )).toBe(true);

    // Dirty edits must reset when navigating directly to another contact's edit route
    await page.locator('cb-contact-form input[name="firstName"]').fill('Unsaved Name');
    await page.locator('cb-contact-form textarea[name="notes"]').fill('Unsaved draft note');
    await page.locator('cb-contact-form .group-radio-label', { hasText: 'Friends' }).click();
    await expect(page.locator('cb-contact-form input[type="radio"][value="Friends"]')).toBeChecked();

    await page.evaluate(() => {
      const link = document.createElement('a');
      link.href = '/contacts/3/edit';
      document.body.append(link);
      link.click();
      link.remove();
    });

    await expect(page).toHaveURL('/contacts/3/edit');
    await expect(page.locator('cb-contact-form input[name="firstName"]')).toHaveValue('Yuki');
    await expect(page.locator('cb-contact-form textarea[name="notes"]'))
      .toHaveValue('Collaborating on the API redesign project');
    await expect(page.locator('cb-contact-form input[type="radio"][value="Work"]')).toBeChecked();
    expect(await page.evaluate(
      () => (window as Window & { __editNavSentinel?: boolean }).__editNavSentinel,
    )).toBe(true);
  });

  test('editing and saving notes updates contact detail', async ({ page, request }) => {
    const originalNotes = 'Met at the tech conference in Seattle';
    const updatedNotes = 'Follow up about WebUI roadmap';
    await request.put('/api/contacts/1', { data: { notes: originalNotes } });

    try {
      await page.goto('/contacts/1');
      await expect(page.locator('cb-app')).toHaveJSProperty('$ready', true);
      await expect(page.locator('cb-contact-detail')).toHaveJSProperty('$ready', true);
      await page.locator('cb-contact-detail .icon-edit').click();
      await expect(page).toHaveURL('/contacts/1/edit');
      await expect(page.locator('cb-contact-form')).toHaveJSProperty('$ready', true);
      const notesField = page.locator('cb-contact-form textarea[name="notes"]');
      await expect(notesField).toHaveValue(originalNotes);

      // Typing in the middle of existing notes must keep the caret in place
      await notesField.focus();
      await notesField.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(3, 3));
      await page.keyboard.type(' up');
      await expect(notesField).toHaveValue('Met up at the tech conference in Seattle');
      expect(await notesField.evaluate((el: HTMLTextAreaElement) => el.selectionStart)).toBe(6);

      await notesField.fill(updatedNotes);
      await page.locator('cb-contact-form .save-btn').click();
      await expect(page).toHaveURL('/contacts/1');
      await expect(page.locator('cb-contact-detail .detail-field').filter({ hasText: 'Notes' }))
        .toContainText(updatedNotes);
    } finally {
      await request.put('/api/contacts/1', { data: { notes: originalNotes } });
    }
  });

  test('header search input syncs programmatic clear after user input', async ({ page }) => {
    await page.goto('/');
    await expect(page.locator('cb-app')).toHaveJSProperty('$ready', true);
    await expect(page.locator('cb-header')).toHaveJSProperty('$ready', true);
    const search = page.locator('cb-header .search-input');
    await search.fill('Sarah');
    await expect(search).toHaveValue('Sarah');
    await expect(page.locator('cb-app')).toHaveJSProperty('searchQuery', 'Sarah');

    await page.locator('cb-app').evaluate(async (app: HTMLElement & { searchQuery: string; $whenRendered(): Promise<void> }) => {
      app.searchQuery = '';
      await app.$whenRendered();
    });
    await expect(search).toHaveValue('');
  });
});

// ── Visual regression tests ──────────────────────────────────────

test.describe('visual regression', () => {
  test('dashboard screenshot', async ({ page }) => {
    await page.goto('/');
    await expect(page.locator('cb-page-dashboard .page-title')).toHaveText('Dashboard');
    await expect(page).toHaveScreenshot('dashboard.png', { maxDiffPixelRatio: 0.01 });
  });

  test('contacts page screenshot', async ({ page }) => {
    await page.goto('/contacts');
    await expect(page.locator('cb-page-contacts .page-title')).toHaveText('All Contacts');
    await expect(page).toHaveScreenshot('contacts.png', { maxDiffPixelRatio: 0.01 });
  });

  test('favorites page screenshot', async ({ page }) => {
    await page.goto('/favorites');
    await expect(page.locator('cb-page-favorites .page-title')).toHaveText('Favorites');
    await expect(page).toHaveScreenshot('favorites.png', { maxDiffPixelRatio: 0.01 });
  });

  test('group page screenshot', async ({ page }) => {
    await page.goto('/groups/work');
    await expect(page.locator('cb-page-group .page-title')).toContainText('Work');
    await expect(page).toHaveScreenshot('group-work.png', { maxDiffPixelRatio: 0.01 });
  });

  test('contact detail screenshot', async ({ page }) => {
    await page.goto('/contacts/1');
    await expect(page.locator('cb-contact-detail')).toBeVisible();
    await expect(page).toHaveScreenshot('contact-detail.png', { maxDiffPixelRatio: 0.01 });
  });
});
