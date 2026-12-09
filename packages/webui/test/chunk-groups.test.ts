// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import {
  build,
  createAdvancedChunks,
  createManualChunks,
  prepareBuild,
  type ChunkGroup,
} from "@microsoft/webui/build.js";
import {
  createAdvancedChunks as createAdvancedChunksPure,
  createManualChunks as createManualChunksPure,
} from "@microsoft/webui/chunks.js";

function writeFiles(root: string, files: Record<string, string>): void {
  for (const [rel, content] of Object.entries(files)) {
    const full = path.join(root, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  }
}

function componentSource(tag: string, className: string, extra = ""): string {
  return `${extra}
import { WebUIElement, observable } from '@microsoft/webui-framework';
export class ${className} extends WebUIElement {
  @observable open = false;
}
${className}.define('${tag}');
`;
}

test("build() and prepareBuild() warn on eager static imports defeating <if lazy> with zero false positives", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "webui-lazy-defeat-node-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  writeFiles(dir, {
    "index.html":
      '<!doctype html><html><body><site-header></site-header><app-shell></app-shell><route path="/chats" component="chats-page" exact /><script type="module" src="/index.js"></script></body></html>',
    "index.ts": [
      "import './.webui/lazy.webui.js';",
      "import './site-header/site-header.js';",
      "import './app-shell/app-shell.js';",
      "import './shared-badge/shared-badge.js';",
      "import type { EmojiPicker } from './emoji-picker/emoji-picker';",
      "export type { EmojiPicker };",
      "export const warm = () => import('./emoji-picker/emoji-picker.js');",
    ].join("\n"),
    "site-header/site-header.html": "<shared-badge></shared-badge>",
    "site-header/site-header.ts": componentSource("site-header", "SiteHeader"),
    "shared-badge/shared-badge.html": "<span>Badge</span>",
    "shared-badge/shared-badge.ts": componentSource("shared-badge", "SharedBadge"),
    "app-shell/app-shell.html":
      '<outlet /><if condition="open" lazy><shared-badge></shared-badge><gif-picker></gif-picker></if>',
    "app-shell/app-shell.ts": componentSource("app-shell", "AppShell"),
    "chats-page/chats-page.html":
      '<chat-row></chat-row><if condition="open" lazy><emoji-picker></emoji-picker></if>',
    "chats-page/chats-page.ts": componentSource(
      "chats-page",
      "ChatsPage",
      "import '../emoji-picker/emoji-picker';",
    ),
    "chat-row/chat-row.html": "<div>Row</div>",
    "chat-row/chat-row.ts": componentSource("chat-row", "ChatRow"),
    "emoji-picker/emoji-picker.html": "<div>Emoji</div>",
    "emoji-picker/emoji-picker.ts": componentSource("emoji-picker", "EmojiPicker"),
    "gif-picker/gif-picker.html": "<div>GIF</div>",
    "gif-picker/gif-picker.ts": componentSource("gif-picker", "GifPicker"),
  });

  const options = {
    appDir: dir,
    plugin: "webui",
    modulesOut: path.join(dir, ".webui"),
  };
  const result = build(options);
  const defeats = result.warnings.filter((w) => w.includes("lazy-static-import-defeat"));
  assert.equal(defeats.length, 1, `expected 1 defeat warning, got: ${JSON.stringify(defeats)}`);
  assert.match(defeats[0]!, /<emoji-picker>/);
  assert.match(defeats[0]!, /chats-page::lazy:@0/);
  assert.match(defeats[0]!, /chats-page\/chats-page\.ts/);
  assert.doesNotMatch(defeats[0]!, /shared-badge/);
  assert.doesNotMatch(defeats[0]!, /gif-picker/);

  // Fix the leftover static import by switching to `import type` -> zero defeat warnings.
  writeFileSync(
    path.join(dir, "chats-page/chats-page.ts"),
    componentSource(
      "chats-page",
      "ChatsPage",
      "import type { EmojiPicker } from '../emoji-picker/emoji-picker'; export type T = EmojiPicker;",
    ),
  );
  const prepared = prepareBuild(options);
  const clean = prepared.finish();
  assert.deepEqual(
    clean.warnings.filter((w) => w.includes("lazy-static-import-defeat")),
    [],
  );
});

test("createManualChunks and createAdvancedChunks reduce route chunk fan-out while isolating <if lazy> regions", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "webui-chunk-groups-node-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const chatChildren = [
    ["chat-list", "ChatList"],
    ["chat-row", "ChatRow"],
    ["chat-header", "ChatHeader"],
    ["chat-composer", "ChatComposer"],
    ["chat-status", "ChatStatus"],
    ["chat-filter", "ChatFilter"],
  ] as const;
  const settingsChildren = [
    ["settings-nav", "SettingsNav"],
    ["profile-form", "ProfileForm"],
    ["theme-panel", "ThemePanel"],
    ["notif-panel", "NotifPanel"],
  ] as const;
  const contactChildren = [
    ["contact-list", "ContactList"],
    ["contact-card", "ContactCard"],
    ["contact-detail", "ContactDetail"],
  ] as const;

  const files: Record<string, string> = {
    "index.html":
      '<!doctype html><html><body><app-shell></app-shell><route path="/chats" component="chats-page" exact /><route path="/settings" component="settings-page" exact /><route path="/contacts" component="contacts-page" exact /></body></html>',
    "shell/app-shell.html": "<nav-rail></nav-rail><user-avatar></user-avatar><outlet />",
    "shell/app-shell.ts": componentSource("app-shell", "AppShell"),
    "shell/nav-rail.html": "<nav></nav>",
    "shell/nav-rail.ts": componentSource("nav-rail", "NavRail"),
    "shell/user-avatar.html": "<span>Avatar</span>",
    "shell/user-avatar.ts": componentSource("user-avatar", "UserAvatar"),
    "common/search-box.html": "<input />",
    "common/search-box.ts": componentSource("search-box", "SearchBox"),
    "chats/chats-page.html":
      `<user-avatar></user-avatar><search-box></search-box>${chatChildren.map(([tag]) => `<${tag}></${tag}>`).join("")}` +
      '<if condition="open" lazy><emoji-picker></emoji-picker><emoji-grid></emoji-grid><lazy-tooltip></lazy-tooltip></if>' +
      '<if condition="attach" lazy><attach-modal></attach-modal></if>',
    "chats/chats-page.ts": componentSource("chats-page", "ChatsPage"),
    "settings/settings-page.html":
      `<user-avatar></user-avatar>${settingsChildren.map(([tag]) => `<${tag}></${tag}>`).join("")}` +
      '<if condition="open" lazy><export-dialog></export-dialog><lazy-tooltip></lazy-tooltip></if>',
    "settings/settings-page.ts": componentSource("settings-page", "SettingsPage"),
    "contacts/contacts-page.html":
      `<search-box></search-box>${contactChildren.map(([tag]) => `<${tag}></${tag}>`).join("")}`,
    "contacts/contacts-page.ts": componentSource("contacts-page", "ContactsPage"),
    "lazy/emoji-picker.html": "<div>Emoji</div>",
    "lazy/emoji-picker.ts": componentSource("emoji-picker", "EmojiPicker"),
    "lazy/emoji-grid.html": "<div>Grid</div>",
    "lazy/emoji-grid.ts": componentSource("emoji-grid", "EmojiGrid"),
    "lazy/attach-modal.html": "<dialog></dialog>",
    "lazy/attach-modal.ts": componentSource("attach-modal", "AttachModal"),
    "lazy/export-dialog.html": "<dialog></dialog>",
    "lazy/export-dialog.ts": componentSource("export-dialog", "ExportDialog"),
    "lazy/lazy-tooltip.html": "<span>Tip</span>",
    "lazy/lazy-tooltip.ts": componentSource("lazy-tooltip", "LazyTooltip"),
  };
  for (const [tag, cls] of chatChildren) {
    files[`chats/${tag}.html`] = "<div>chat</div>";
    files[`chats/${tag}.ts`] = componentSource(tag, cls);
  }
  for (const [tag, cls] of settingsChildren) {
    files[`settings/${tag}.html`] = "<div>settings</div>";
    files[`settings/${tag}.ts`] = componentSource(tag, cls);
  }
  for (const [tag, cls] of contactChildren) {
    files[`contacts/${tag}.html`] = "<div>contact</div>";
    files[`contacts/${tag}.ts`] = componentSource(tag, cls);
  }
  writeFiles(dir, files);

  const modulesOut = path.join(dir, ".webui");
  const prepared = prepareBuild({
    appDir: dir,
    plugin: "webui",
    modulesOut,
    metafile: true,
  });
  const preparedGroups = prepared.chunkGroups;
  const result = prepared.finish();
  assert.deepEqual(result.chunkGroups, preparedGroups);
  assert.ok(result.metafile);

  const fileByTag = new Map<string, string>();
  for (const group of preparedGroups) {
    for (const comp of group.components) {
      assert.ok(comp.file);
      fileByTag.set(comp.tag, comp.file);
    }
  }

  // Verify Rollup/Vite manualChunks helper directly from PreparedBuild AND from parsed metafile JSON.
  const manualChunks = createManualChunks(preparedGroups, {
    fallback: () => "vendor-fallback",
  });
  const fromMetafile = createManualChunksPure(JSON.parse(result.metafile), {
    modulesDir: modulesOut,
    fallback: () => "vendor-fallback",
  });

  // Entry components stay in main entry chunk (undefined, NOT routed to fallback!).
  for (const tag of ["app-shell", "nav-rail", "user-avatar"]) {
    assert.equal(manualChunks(fileByTag.get(tag)!), undefined);
    assert.equal(fromMetafile(fileByTag.get(tag)!), undefined);
  }

  // Exact before -> after chunk count reduction per route (excluding already-loaded entry).
  const chatsTags = ["chats-page", ...chatChildren.map(([t]) => t), "search-box"];
  const chatsChunks = new Set(chatsTags.map((tag) => manualChunks(fileByTag.get(tag)!)));
  assert.equal(chatsTags.length, 8);
  assert.deepEqual([...chatsChunks].sort(), ["webui-route-chats", "webui-shared-0"]);

  const settingsTags = ["settings-page", ...settingsChildren.map(([t]) => t)];
  const settingsChunks = new Set(settingsTags.map((tag) => manualChunks(fileByTag.get(tag)!)));
  assert.equal(settingsTags.length, 5);
  assert.deepEqual([...settingsChunks], ["webui-route-settings"]);

  const contactsTags = ["contacts-page", ...contactChildren.map(([t]) => t), "search-box"];
  const contactsChunks = new Set(contactsTags.map((tag) => manualChunks(fileByTag.get(tag)!)));
  assert.equal(contactsTags.length, 5);
  assert.deepEqual([...contactsChunks].sort(), ["webui-route-contacts", "webui-shared-0"]);

  // Strict <if lazy> boundary isolation: lazy packs coalesce per pack and NEVER share a chunk with eager routes.
  const eagerChunkNames = new Set([...chatsChunks, ...settingsChunks, ...contactsChunks, "vendor-fallback"]);
  const emojiChunk = manualChunks(fileByTag.get("emoji-picker")!);
  assert.equal(emojiChunk, "webui-lazy-chats-page-0");
  assert.equal(manualChunks(fileByTag.get("emoji-grid")!), emojiChunk);
  assert.equal(manualChunks(fileByTag.get("attach-modal")!), "webui-lazy-chats-page-1");
  assert.equal(manualChunks(fileByTag.get("export-dialog")!), "webui-lazy-settings-page-0");
  assert.equal(manualChunks(fileByTag.get("lazy-tooltip")!), "webui-lazy-shared-0");
  for (const lazyTag of ["emoji-picker", "emoji-grid", "attach-modal", "export-dialog", "lazy-tooltip"]) {
    const assigned = manualChunks(fileByTag.get(lazyTag)!);
    assert.ok(assigned && !eagerChunkNames.has(assigned), `lazy tag ${lazyTag} leaked into ${assigned}`);
  }

  // Non-component module falls through to fallback cleanly.
  assert.equal(manualChunks("/app/node_modules/some-lib/index.js"), "vendor-fallback");

  // groupLazyPacks: false keeps lazy components ungrouped AND still blocks fallback from swallowing them!
  const ungroupedLazy = createManualChunks(preparedGroups, {
    groupLazyPacks: false,
    fallback: () => "vendor-fallback",
  });
  assert.equal(ungroupedLazy(fileByTag.get("emoji-picker")!), undefined);
  assert.equal(ungroupedLazy(fileByTag.get("chats-page")!), "webui-route-chats");
  assert.equal(ungroupedLazy("/app/node_modules/some-lib/index.js"), "vendor-fallback");

  // entryChunk option supports boolean true or custom string name.
  const splitEntry = createManualChunks(preparedGroups, { entryChunk: true });
  assert.equal(splitEntry(fileByTag.get("app-shell")!), "webui-entry");
  const namedEntry = createManualChunks(preparedGroups, { entryChunk: "app-shell-vendor" });
  assert.equal(namedEntry(fileByTag.get("app-shell")!), "app-shell-vendor");

  // Verify Rolldown / Vite 8 createAdvancedChunks helper contract and priorities.
  const advanced = createAdvancedChunks(preparedGroups);
  const advancedPure = createAdvancedChunksPure(JSON.parse(result.metafile), {
    modulesDir: modulesOut,
  });
  assert.equal(advanced.groups.length, advancedPure.groups.length);
  // Entry is excluded by default (entryChunk: false).
  assert.ok(!advanced.groups.some((g) => g.name === "webui-entry"));
  const chatsRule = advanced.groups.find((g) => g.name === "webui-route-chats")!;
  const emojiRule = advanced.groups.find((g) => g.name === "webui-lazy-chats-page-0")!;
  assert.ok(chatsRule && emojiRule);
  assert.equal(chatsRule.includeDependenciesRecursively, false);
  assert.equal(emojiRule.includeDependenciesRecursively, false);
  assert.ok(
    emojiRule.priority > chatsRule.priority,
    "lazy rules must outrank eager route rules",
  );
  assert.equal(chatsRule.test(fileByTag.get("chats-page")!), true);
  assert.equal(chatsRule.test(fileByTag.get("chat-row")!), true);
  assert.equal(chatsRule.test(fileByTag.get("emoji-picker")!), false);
  assert.equal(emojiRule.test(fileByTag.get("emoji-picker")!), true);
  assert.equal(emojiRule.test(fileByTag.get("emoji-grid")!), true);
  assert.equal(emojiRule.test(fileByTag.get("chats-page")!), false);
});

test("chunk helpers normalize Windows paths, query suffixes, virtual IDs, and package specifiers", () => {
  const synthetic: ChunkGroup[] = [
    {
      name: "route-chats",
      kind: "route",
      consumers: ["route:/chats"],
      routes: ["/chats"],
      components: [
        {
          tag: "chats-page",
          module: "../src/chats/chats-page.ts",
          file: "C:/Repo/src/chats/chats-page.ts",
        },
      ],
    },
    {
      name: "lazy-chats-0",
      kind: "lazy",
      consumers: ["lazy:chats-page::lazy:@0"],
      regions: ["chats-page::lazy:@0"],
      components: [
        {
          tag: "vendor-picker",
          module: "@contoso/ui/picker.js",
        },
      ],
    },
  ];

  const manualChunks = createManualChunks(synthetic, { prefix: "" });
  assert.equal(manualChunks("c:\\Repo\\src\\chats\\chats-page.ts"), "route-chats");
  assert.equal(manualChunks("\\\\?\\C:\\Repo\\src\\chats\\chats-page.ts?v=123"), "route-chats");
  assert.equal(manualChunks("file:///C:/Repo/src/chats/chats-page.ts#hash"), "route-chats");
  assert.equal(manualChunks("@contoso/ui/picker.js"), "lazy-chats-0");
  assert.equal(
    manualChunks("/app/node_modules/@contoso/ui/picker.js?commonjs-proxy"),
    "lazy-chats-0",
  );
  assert.equal(manualChunks("\0virtual:vite-helper"), undefined);

  const advanced = createAdvancedChunks(synthetic, { prefix: "" });
  const vendorRule = advanced.groups.find((g) => g.name === "lazy-chats-0")!;
  assert.equal(vendorRule.test("/app/node_modules/@contoso/ui/picker.js"), true);
  assert.equal(vendorRule.test("\0virtual:vite-helper"), false);
});

test("chunk helpers resolve extensionless relative overrides, package exports, symlinks, and custom aliases", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "webui-chunk-resolve-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  writeFiles(dir, {
    "src/index.html": "<app-shell></app-shell>",
    "src/app-shell/app-shell.html":
      '<if condition="open" lazy><local-picker></local-picker><local-modal></local-modal><vendor-picker></vendor-picker><vendor-widget></vendor-widget><aliased-panel></aliased-panel></if>',
    "src/app-shell/app-shell.ts": componentSource("app-shell", "AppShell"),
    "src/local-picker/local-picker.html": "<div>Local picker</div>",
    "src/custom/picker.ts": componentSource("local-picker", "LocalPicker"),
    "src/local-modal/local-modal.html": "<dialog></dialog>",
    "src/custom/modal.ts": componentSource("local-modal", "LocalModal"),
    "src/vendor-picker/vendor-picker.html": "<div>Vendor picker</div>",
    "src/vendor-widget/vendor-widget.html": "<div>Vendor widget</div>",
    "src/aliased-panel/aliased-panel.html": "<div>Aliased</div>",
    "src/aliased/real-panel.ts": componentSource("aliased-panel", "AliasedPanel"),
    // Real package using conditional & wildcard `exports` mapping to `dist/*`.
    "packages/vendor-ui/package.json": JSON.stringify({
      name: "@vendor/ui",
      type: "module",
      exports: {
        ".": { import: "./dist/index.mjs" },
        "./picker": {
          types: "./dist/picker.d.ts",
          import: "./dist/picker.js",
          default: "./dist/picker.cjs",
        },
        "./widgets/*": {
          browser: "./dist/widgets/*.browser.js",
          import: "./dist/widgets/*.js",
        },
      },
    }),
    "packages/vendor-ui/dist/index.mjs": "export const root = true;\n",
    "packages/vendor-ui/dist/picker.d.ts": "export declare class VendorPicker {}\n",
    "packages/vendor-ui/dist/picker.js": "export class VendorPicker {}\n",
    "packages/vendor-ui/dist/widgets/date.browser.js": "export class DateWidget {}\n",
  });

  // Link packages/vendor-ui into node_modules/@vendor/ui to exercise symlink + realpath matching.
  const vendorScope = path.join(dir, "node_modules", "@vendor");
  mkdirSync(vendorScope, { recursive: true });
  const pkgRealDir = path.join(dir, "packages", "vendor-ui");
  const pkgLinkDir = path.join(vendorScope, "ui");
  symlinkSync(pkgRealDir, pkgLinkDir, process.platform === "win32" ? "junction" : "dir");

  const modulesOut = path.join(dir, ".webui");
  const prepared = prepareBuild({
    appDir: path.join(dir, "src"),
    plugin: "webui",
    modulesOut,
    componentModules: {
      "local-picker": "../src/custom/picker",
      "local-modal": "../src/custom/modal.js",
      "vendor-picker": "@vendor/ui/picker",
      "vendor-widget": "@vendor/ui/widgets/date",
      "aliased-panel": "#ui/aliased-panel",
    },
  });
  const groups = prepared.chunkGroups;
  prepared.finish();

  const customPickerPath = realpathSync(path.join(dir, "src/custom/picker.ts"));
  const customModalPath = realpathSync(path.join(dir, "src/custom/modal.ts"));
  const aliasedPanelPath = realpathSync(path.join(dir, "src/aliased/real-panel.ts"));
  const vendorPickerSymlinkPath = path.join(pkgLinkDir, "dist/picker.js");
  const vendorPickerRealPath = realpathSync(path.join(pkgRealDir, "dist/picker.js"));
  const vendorWidgetRealPath = realpathSync(path.join(pkgRealDir, "dist/widgets/date.browser.js"));

  const customResolver = (specifier: string) =>
    specifier === "#ui/aliased-panel" ? aliasedPanelPath : undefined;

  // Test both directly from `prepared.chunkGroups` AND with `file` stripped (metafile/override case).
  const strippedGroups: ChunkGroup[] = groups.map((group) => ({
    ...group,
    components: group.components.map(({ tag, module }) => ({ tag, module })),
  }));

  for (const input of [groups, strippedGroups]) {
    const manualChunks = createManualChunks(input, {
      modulesDir: modulesOut,
      resolve: customResolver,
      fallback: () => "eager-vendor",
    });

    // None of these lazy overrides may fall through to `eager-vendor`!
    assert.equal(manualChunks(customPickerPath), "webui-lazy-app-shell-0");
    assert.equal(manualChunks(customModalPath), "webui-lazy-app-shell-0");
    assert.equal(manualChunks(vendorPickerSymlinkPath), "webui-lazy-app-shell-0");
    assert.equal(manualChunks(vendorPickerRealPath), "webui-lazy-app-shell-0");
    assert.equal(manualChunks(vendorWidgetRealPath), "webui-lazy-app-shell-0");
    assert.equal(manualChunks(aliasedPanelPath), "webui-lazy-app-shell-0");
    // Unrelated package file still falls through to fallback.
    assert.equal(
      manualChunks(path.join(dir, "node_modules/@other/lib/index.js")),
      "eager-vendor",
    );

    const advanced = createAdvancedChunks(input, {
      modulesDir: modulesOut,
      resolve: customResolver,
    });
    const lazyRule = advanced.groups.find((g) => g.name === "webui-lazy-app-shell-0")!;
    assert.ok(lazyRule);
    assert.equal(lazyRule.test(customPickerPath), true);
    assert.equal(lazyRule.test(customModalPath), true);
    assert.equal(lazyRule.test(vendorPickerSymlinkPath), true);
    assert.equal(lazyRule.test(vendorPickerRealPath), true);
    assert.equal(lazyRule.test(vendorWidgetRealPath), true);
    assert.equal(lazyRule.test(aliasedPanelPath), true);
    assert.equal(lazyRule.test(path.join(dir, "node_modules/@other/lib/index.js")), false);
  }
});

test("conflicting group claims on a shared facade file leave the shared file to normal bundler placement", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "webui-chunk-conflict-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  writeFiles(dir, {
    "src/index.html": "<app-shell></app-shell>",
    "src/app-shell/app-shell.html":
      '<entry-badge></entry-badge><if condition="open" lazy><facade-dialog></facade-dialog><lazy-only-panel></lazy-only-panel><lazy-facade-a></lazy-facade-a><lazy-facade-b></lazy-facade-b></if>',
    "src/app-shell/app-shell.ts": componentSource("app-shell", "AppShell"),
    "src/entry-badge/entry-badge.html": "<span>Badge</span>",
    "src/facade-dialog/facade-dialog.html": "<dialog></dialog>",
    "src/lazy-only-panel/lazy-only-panel.html": "<div>Lazy only</div>",
    "src/lazy-only-panel/lazy-only-panel.ts": componentSource("lazy-only-panel", "LazyOnlyPanel"),
    "src/lazy-facade-a/lazy-facade-a.html": "<div>A</div>",
    "src/lazy-facade-b/lazy-facade-b.html": "<div>B</div>",
    // Shared facade defining both an entry tag (`entry-badge`) and a lazy tag (`facade-dialog`).
    "src/shared-facade.ts": [
      componentSource("entry-badge", "EntryBadge"),
      componentSource("facade-dialog", "FacadeDialog"),
    ].join("\n"),
    // Lazy-only facade defining two tags in the SAME lazy group (not a conflict).
    "src/lazy-facade.ts": [
      componentSource("lazy-facade-a", "LazyFacadeA"),
      componentSource("lazy-facade-b", "LazyFacadeB"),
    ].join("\n"),
    // Package whose two different export subpaths resolve to the same dist file.
    "node_modules/@vendor/shared/package.json": JSON.stringify({
      name: "@vendor/shared",
      type: "module",
      exports: {
        "./entry": "./dist/bundle.js",
        "./lazy": "./dist/bundle.js",
      },
    }),
    "node_modules/@vendor/shared/dist/bundle.js": "export const shared = true;\n",
  });

  const modulesOut = path.join(dir, ".webui");
  const prepared = prepareBuild({
    appDir: path.join(dir, "src"),
    plugin: "webui",
    modulesOut,
    componentModules: {
      "entry-badge": "../src/shared-facade",
      "facade-dialog": "../src/shared-facade",
      "lazy-facade-a": "../src/lazy-facade",
      "lazy-facade-b": "../src/lazy-facade",
    },
  });
  const groups = prepared.chunkGroups;
  prepared.finish();

  const sharedFacadePath = realpathSync(path.join(dir, "src/shared-facade.ts"));
  const lazyOnlyPanelPath = realpathSync(path.join(dir, "src/lazy-only-panel/lazy-only-panel.ts"));
  const lazyFacadePath = realpathSync(path.join(dir, "src/lazy-facade.ts"));

  const manualChunks = createManualChunks(groups, {
    modulesDir: modulesOut,
    fallback: () => "vendor-fallback",
  });
  // Shared entry+lazy facade must NOT be assigned to the lazy chunk (or fallback),
  // so entry never pulls lazy-only siblings into startup.
  assert.equal(manualChunks(sharedFacadePath), undefined);
  // Lazy-only siblings and same-group facades stay grouped in the lazy chunk.
  assert.equal(manualChunks(lazyOnlyPanelPath), "webui-lazy-app-shell-0");
  assert.equal(manualChunks(lazyFacadePath), "webui-lazy-app-shell-0");

  // Even with entryChunk: true, a cross-group conflict stays undefined (normal placement).
  const manualWithEntryChunk = createManualChunks(groups, {
    modulesDir: modulesOut,
    entryChunk: true,
    fallback: () => "vendor-fallback",
  });
  assert.equal(manualWithEntryChunk(sharedFacadePath), undefined);
  assert.equal(manualWithEntryChunk(lazyOnlyPanelPath), "webui-lazy-app-shell-0");

  // Rolldown / Vite 8 createAdvancedChunks must also exclude the shared facade from the lazy rule.
  const advanced = createAdvancedChunks(groups, { modulesDir: modulesOut });
  const lazyRule = advanced.groups.find((g) => g.name === "webui-lazy-app-shell-0")!;
  assert.ok(lazyRule);
  assert.equal(lazyRule.test(sharedFacadePath), false);
  assert.equal(lazyRule.test(lazyOnlyPanelPath), true);
  assert.equal(lazyRule.test(lazyFacadePath), true);

  // Two distinct package specifiers resolving through `exports` to the same dist file
  // must also be treated as conflicted across groups.
  const pkgBundlePath = realpathSync(path.join(dir, "node_modules/@vendor/shared/dist/bundle.js"));
  const syntheticPkgConflict: ChunkGroup[] = [
    {
      name: "entry",
      kind: "entry",
      consumers: ["entry:index.html"],
      components: [{ tag: "entry-pkg", module: "@vendor/shared/entry" }],
    },
    {
      name: "lazy-app-shell-0",
      kind: "lazy",
      consumers: ["lazy:app-shell::lazy:@0"],
      regions: ["app-shell::lazy:@0"],
      components: [
        { tag: "lazy-pkg", module: "@vendor/shared/lazy" },
        { tag: "lazy-only-panel", module: "../src/lazy-only-panel/lazy-only-panel.ts", file: lazyOnlyPanelPath },
      ],
    },
  ];
  const pkgManual = createManualChunks(syntheticPkgConflict, {
    modulesDir: modulesOut,
    fallback: () => "vendor-fallback",
  });
  assert.equal(pkgManual(pkgBundlePath), undefined);
  assert.equal(pkgManual("@vendor/shared/lazy"), undefined);
  assert.equal(pkgManual(lazyOnlyPanelPath), "webui-lazy-app-shell-0");

  const pkgAdvanced = createAdvancedChunks(syntheticPkgConflict, { modulesDir: modulesOut });
  const pkgLazyRule = pkgAdvanced.groups.find((g) => g.name === "webui-lazy-app-shell-0")!;
  assert.ok(pkgLazyRule);
  assert.equal(pkgLazyRule.test(pkgBundlePath), false);
  assert.equal(pkgLazyRule.test("@vendor/shared/lazy"), false);
  assert.equal(pkgLazyRule.test(lazyOnlyPanelPath), true);
});

test("chunk helpers preserve leading # aliases, identity-changing queries, active export conditions, authoritative custom resolve, and exact package copies", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "webui-chunk-precision-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  writeFiles(dir, {
    "src/picker.ts": "export class Picker {}\n",
    "src/replaced-picker.ts": "export class ReplacedPicker {}\n",
    "src/shell-alias.ts": "export class ShellAlias {}\n",
    "src/dialog-alias.ts": "export class DialogAlias {}\n",
    // Conditional exports package with distinct development vs production/default entries.
    "node_modules/@vendor/cond/package.json": JSON.stringify({
      name: "@vendor/cond",
      type: "module",
      exports: {
        "./picker": {
          development: "./dist/picker.dev.js",
          production: "./dist/picker.prod.js",
          default: "./dist/picker.default.js",
        },
      },
    }),
    "node_modules/@vendor/cond/dist/picker.dev.js": "export const mode = 'dev';\n",
    "node_modules/@vendor/cond/dist/picker.prod.js": "export const mode = 'prod';\n",
    "node_modules/@vendor/cond/dist/picker.default.js": "export const mode = 'default';\n",
    // Separate nested copy of `@vendor/cond` inside another dependency.
    "node_modules/other/node_modules/@vendor/cond/dist/picker.default.js":
      "export const copy = 'nested';\n",
    "node_modules/other/node_modules/@vendor/cond/picker":
      "export const copy = 'nested-raw';\n",
  });

  const modulesDir = path.join(dir, ".webui");
  mkdirSync(modulesDir, { recursive: true });
  const pickerFile = realpathSync(path.join(dir, "src/picker.ts"));
  const replacedPickerFile = realpathSync(path.join(dir, "src/replaced-picker.ts"));
  const devEntry = realpathSync(path.join(dir, "node_modules/@vendor/cond/dist/picker.dev.js"));
  const prodEntry = realpathSync(path.join(dir, "node_modules/@vendor/cond/dist/picker.prod.js"));
  const defaultEntry = realpathSync(
    path.join(dir, "node_modules/@vendor/cond/dist/picker.default.js"),
  );
  const nestedCopy = realpathSync(
    path.join(dir, "node_modules/other/node_modules/@vendor/cond/dist/picker.default.js"),
  );

  // 1. Leading `#` subpath imports in different groups must NOT collapse to `""` and conflict.
  const hashGroups: ChunkGroup[] = [
    {
      name: "entry",
      kind: "entry",
      consumers: ["entry:index.html"],
      components: [{ tag: "ui-shell", module: "#ui/shell" }],
    },
    {
      name: "lazy-app-0",
      kind: "lazy",
      consumers: ["lazy:app::lazy:@0"],
      regions: ["app::lazy:@0"],
      components: [{ tag: "ui-dialog", module: "#ui/dialog" }],
    },
  ];
  const hashManual = createManualChunks(hashGroups, { modulesDir });
  assert.equal(hashManual("#ui/shell"), undefined);
  assert.equal(hashManual("#ui/dialog"), "webui-lazy-app-0");
  const hashAdv = createAdvancedChunks(hashGroups, { modulesDir });
  const hashLazyRule = hashAdv.groups.find((g) => g.name === "webui-lazy-app-0")!;
  assert.ok(hashLazyRule);
  assert.equal(hashLazyRule.test("#ui/dialog"), true);
  assert.equal(hashLazyRule.test("#ui/shell"), false);

  // 2. Identity-changing queries (`?raw`, `?url`) must NOT match plain component modules,
  //    while identity-preserving cache-busters (`?v=123`) and Rollup CJS suffixes still match.
  const queryGroups: ChunkGroup[] = [
    {
      name: "lazy-app-0",
      kind: "lazy",
      consumers: ["lazy:app::lazy:@0"],
      regions: ["app::lazy:@0"],
      components: [{ tag: "local-picker", module: "../src/picker.ts", file: pickerFile }],
    },
  ];
  const queryManual = createManualChunks(queryGroups, { modulesDir });
  assert.equal(queryManual(pickerFile), "webui-lazy-app-0");
  assert.equal(queryManual(`${pickerFile}?v=abc123`), "webui-lazy-app-0");
  assert.equal(queryManual(`${pickerFile}?commonjs-proxy`), "webui-lazy-app-0");
  assert.equal(queryManual(`${pickerFile}?raw`), undefined);
  assert.equal(queryManual(`${pickerFile}?url`), undefined);
  assert.equal(queryManual(`${pickerFile}?raw&v=abc123`), undefined);

  const queryAdv = createAdvancedChunks(queryGroups, { modulesDir });
  const queryRule = queryAdv.groups[0]!;
  assert.equal(queryRule.test(pickerFile), true);
  assert.equal(queryRule.test(`${pickerFile}?v=abc123`), true);
  assert.equal(queryRule.test(`${pickerFile}?raw`), false);
  assert.equal(queryRule.test(`${pickerFile}?url`), false);

  // 3. Active export conditions: default conditions (`browser`, `module`, `import`, `default`)
  //    claim ONLY `picker.default.js` (NOT `picker.dev.js`, `picker.prod.js`, or nested copy).
  const condGroups: ChunkGroup[] = [
    {
      name: "lazy-cond-0",
      kind: "lazy",
      consumers: ["lazy:cond::lazy:@0"],
      regions: ["cond::lazy:@0"],
      components: [{ tag: "cond-picker", module: "@vendor/cond/picker" }],
    },
  ];
  const defaultCondManual = createManualChunks(condGroups, { modulesDir });
  assert.equal(defaultCondManual(defaultEntry), "webui-lazy-cond-0");
  assert.equal(defaultCondManual(devEntry), undefined);
  assert.equal(defaultCondManual(prodEntry), undefined);
  // Nested duplicate copy under another package must NEVER match once resolved on disk.
  assert.equal(defaultCondManual(nestedCopy), undefined);
  assert.equal(
    defaultCondManual(path.join(dir, "node_modules/other/node_modules/@vendor/cond/picker")),
    undefined,
  );

  // Explicit `development` condition claims ONLY `picker.dev.js`.
  const devCondManual = createManualChunks(condGroups, {
    modulesDir,
    conditions: ["browser", "development", "import", "default"],
  });
  assert.equal(devCondManual(devEntry), "webui-lazy-cond-0");
  assert.equal(devCondManual(prodEntry), undefined);
  assert.equal(devCondManual(defaultEntry), undefined);

  // Explicit `production` condition claims ONLY `picker.prod.js`.
  const prodCondAdv = createAdvancedChunks(condGroups, {
    modulesDir,
    conditions: ["browser", "production", "import", "default"],
  });
  const prodRule = prodCondAdv.groups[0]!;
  assert.equal(prodRule.test(prodEntry), true);
  assert.equal(prodRule.test(devEntry), false);
  assert.equal(prodRule.test(defaultEntry), false);
  assert.equal(prodRule.test(nestedCopy), false);

  // 4. Authoritative custom `resolve`: returning a replacement path claims ONLY
  //    the replacement and does NOT also claim the original `component.file`.
  const authManual = createManualChunks(queryGroups, {
    modulesDir,
    resolve: (spec) => (spec === "../src/picker.ts" ? replacedPickerFile : undefined),
  });
  assert.equal(authManual(replacedPickerFile), "webui-lazy-app-0");
  assert.equal(authManual(pickerFile), undefined);

  const authAdv = createAdvancedChunks(queryGroups, {
    modulesDir,
    resolve: (spec) => (spec === "../src/picker.ts" ? replacedPickerFile : undefined),
  });
  assert.equal(authAdv.groups[0]!.test(replacedPickerFile), true);
  assert.equal(authAdv.groups[0]!.test(pickerFile), false);
});
