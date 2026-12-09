// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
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
