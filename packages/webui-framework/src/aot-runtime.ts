// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Thin shared runtime imported by compiler-generated `*.client.mjs` modules.
 *
 * Keeps generated client ES modules minimal, tree-shakeable, zero-`eval`, and
 * strict CSP + Trusted Types compliant.
 */

export {
  _cl,
  _clf,
  _cn,
  _el,
  _els,
  _ev,
  _evs,
  _fh,
  _ft,
  _hk,
  _ho,
  _hs,
  _la,
  _lb,
  _lt,
  _ms,
  _ob,
  _pb,
  _po,
  _pt,
  _pr,
  _r,
  _raw,
  _rb,
  _re,
  _rm,
  _ro,
  _rs,
  _rso,
  _s,
  _sa,
  _sb,
  _sc,
  _sk,
  _sp,
  _ssi,
  _t,
  _U,
  _ul,
  _vw,
  _wl,
  _wr,
  clearTplCache,
  collectAotTemplates,
  getTplCacheSize,
} from './element/dom.js';
export { _glz, _rll, _rls, _rlz } from './element/lazy-aot.js';
export { _ii, _il, _im, _ip, _is, _ix, type I18nScope } from './element/i18n-aot.js';
export {
  afterHydrateRoot as _ah,
  disposeView as _dv,
  _ce,
  _cond,
  _db,
  _dc,
  _dd,
  _dr,
  _forF,
  _forG,
  _hc,
  _hcs,
  _hrf,
  _hrg,
  _pc,
  _ufc,
  _rc,
  _rf,
  _rg,
  _rn,
  _stb,
  _vp,
} from './element/diff.js';
export { aotRegistry, _r1, registerAotTemplates as _reg } from './element/dom.js';
export type {
  AotBlockSpec,
  AotComponentSpec,
  AotGeneralRepeat,
  AotHost,
  AotHtmlBox,
  AotLeafRow,
  AotLeafSpec,
  AotScope,
  AotView,
  ComponentStyles,
} from './element/aot-types.js';
