// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time operand contracts and one-time preparation of compiled `server.json`.

use std::fmt::Write as _;

use crate::analyze::AnalyzedProtocol;

pub(super) fn emit(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let slots = &analyzed.message_slots;
    let _ = writeln!(out, "const _IM_SLOTS = {};", slots.len());
    if analyzed.flags.has_message_paths {
        out.push_str("const _IM_ARGS = [");
        for (&slot, live) in slots {
            if slot != 0 {
                out.push(',');
            }
            let _ = write!(out, "{live}");
        }
        out.push_str("];\n");
    }
    out.push_str(
        r#"const _localePacks = new WeakMap();
function _requireLocalePack(options) {
  const programs = _localePacks.get(options?.localePack);
  if (programs === undefined) {
    throw new TypeError("missing or invalid localePack; use { localePack: prepareLocalePack(server) } from this module, not state.$webui.i18n");
  }
  return programs;
}
function _invalidPack(reason) {
  throw new TypeError(reason + "; supply server.json compiled for this build");
}
function _localePart(part, digits) {
  for (let i = 0; i < part.length; i++) {
    const c = part.charCodeAt(i);
    if (digits ? c < 48 || c > 57 : (c | 32) < 97 || (c | 32) > 122) return false;
  }
  return true;
}
function _validLocale(tag) {
  if (typeof tag !== "string" || tag.length > 12) return false;
  const parts = tag.split("-");
  const lang = parts[0];
  if (lang.length < 2 || lang.length > 3 || !_localePart(lang, false)) return false;
  let i = 1;
  if (parts[i]?.length === 4 && _localePart(parts[i], false)) i++;
  if (i === parts.length) return true;
  const region = parts[i];
  return i + 1 === parts.length && (region.length === 2 || region.length === 3)
    && _localePart(region, region.length === 3);
}
export function prepareLocalePack(server) {
  if (typeof server === "string") {
    try { server = JSON.parse(server); }
    catch { _invalidPack("invalid i18n pack JSON"); }
  }
  if (!_isObj(server)) _invalidPack("invalid i18n pack: server must be an object");
  if (!_BUILD_ID) throw new Error("missing build ID; rebuild the application before preparing a locale pack");
  if (!_h(server, "id") || server.id !== _BUILD_ID) {
    _invalidPack("i18n pack id mismatch: expected " + _BUILD_ID);
  }
  const locale = _h(server, "locale") ? server.locale : null;
  if (!_validLocale(locale)) _invalidPack("invalid i18n locale: expected language[-Script][-REGION]");
  const messages = _h(server, "messages") ? server.messages : null;
  if (!Array.isArray(messages) || messages.length !== _IM_SLOTS) {
    _invalidPack("invalid i18n messages: expected " + _IM_SLOTS + " slots");
  }
  const programs = new Array(_IM_SLOTS);
"#,
    );
    if analyzed.flags.has_message_paths {
        out.push_str("  let rules;\n");
    }
    out.push_str(
        r#"  for (let slot = 0; slot < _IM_SLOTS; slot++) {
    const raw = _h(messages, slot) ? messages[slot] : undefined;
    if (typeof raw === "string") {
      programs[slot] = raw;
      continue;
    }
"#,
    );
    if analyzed.flags.has_message_paths {
        out.push_str(
            r#"    if (_IM_ARGS[slot] === 0) _invalidPack("expected a static i18n string at slot " + slot);
    if (_isObj(raw)) {
      if (!rules) {
        if (!Intl.PluralRules.supportedLocalesOf(locale).length) _invalidPack("No cardinal plural rules for " + locale);
        rules = new Intl.PluralRules(locale);
      }
      programs[slot] = _preparePlural(raw, slot, rules);
    } else {
      programs[slot] = _preparePhrase(raw, slot);
    }
"#,
        );
    } else {
        out.push_str("    _invalidPack(\"expected a static i18n string at slot \" + slot);\n");
    }
    // The handle exposes neither the copied programs nor any symbols that
    // another object or another instance of this module can use as a brand.
    out.push_str(
        r#"  }
  const handle = Object.freeze(Object.create(null));
  _localePacks.set(handle, programs);
  return handle;
}
"#,
    );
    if analyzed.flags.has_message_paths {
        emit_dynamic_preparation(out);
    }
}

fn emit_dynamic_preparation(out: &mut String) {
    // The linker permits 1,024 insertions (2,049 alternating parts) and
    // 256 plural forms plus `n`. Bound copies before allocating from input.
    out.push_str(
        r#"function _liveArg(index, slot) {
  return Number.isInteger(index) && index >= 0 && index < 16 && (_IM_ARGS[slot] & (1 << index)) !== 0;
}
function _preparePhrase(raw, slot) {
  if (typeof raw === "string") return raw;
  if (!Array.isArray(raw)) _invalidPack("invalid i18n phrase at slot " + slot);
  const len = raw.length;
  if ((len & 1) === 0 || len > 2049) _invalidPack("invalid i18n parts length at slot " + slot);
  const parts = new Array(len);
  for (let i = 0; i < len; i++) {
    const part = _h(raw, i) ? raw[i] : undefined;
    if ((i & 1) === 0) {
      if (typeof part !== "string") _invalidPack("invalid i18n parts literal at slot " + slot);
    } else if (!_liveArg(part, slot)) {
      _invalidPack("invalid i18n arg index at slot " + slot + " part " + i);
    }
    parts[i] = part;
  }
  return parts;
}
function _preparePlural(raw, slot, rules) {
  const n = _h(raw, "n") ? raw.n : undefined;
  if (!_liveArg(n, slot)) _invalidPack("invalid i18n plural selector at slot " + slot);
  const keys = Object.getOwnPropertyNames(raw);
  if (keys.length > 257) _invalidPack("too many i18n plural branches at slot " + slot);
  let exact, categories, other;
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    if (key === "n") continue;
    const phrase = _preparePhrase(raw[key], slot);
    if (key === "other") {
      other = phrase;
    } else if (key === "zero" || key === "one" || key === "two" || key === "few" || key === "many") {
      (categories ??= Object.create(null))[key] = phrase;
    } else {
      const count = Number(key.slice(1));
      if (!Number.isSafeInteger(count) || count < 0 || key !== "=" + count) {
        _invalidPack("invalid i18n plural branch at slot " + slot + ": use a cardinal category or =N");
      }
      (exact ??= new Map()).set(count, phrase);
    }
  }
  if (other === undefined) _invalidPack("invalid i18n plural program missing `other` at slot " + slot);
  return { n, exact, categories, other, rules };
}
"#,
    );
}
