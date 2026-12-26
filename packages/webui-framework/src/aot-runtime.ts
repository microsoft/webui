// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Thin shared runtime imported by compiler-generated `*.client.mjs` modules.
 *
 * Keeps generated client ES modules minimal, tree-shakeable, zero-`eval`, and
 * strict CSP + Trusted Types compliant.
 */

export {
  _clf,
  _cn,
  _el,
  _els,
  _ev,
  _fc,
  _fh,
  _ft,
  _glz,
  _hs,
  _la,
  _lb,
  _lt,
  _mv,
  _ne,
  _ns,
  _pr,
  _pt,
  _r,
  _raw,
  _rll,
  _rlz,
  _rm,
  _rs,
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
} from './element/dom.js';
export {
  _cond,
  _dc,
  _dr,
  _forF,
  _forG,
  _hc,
  _hrf,
  _hrg,
  _rc,
  _rf,
  _rg,
  _rn,
} from './element/diff.js';
export { registerAotTemplates as _reg } from './element/dom.js';
export type {
  AotBlockSpec,
  AotComponentSpec,
  AotHost,
  AotHtmlBox,
  AotLeafRow,
  AotLeafSpec,
  AotScope,
  AotView,
  ComponentStyles,
} from './element/aot-types.js';
