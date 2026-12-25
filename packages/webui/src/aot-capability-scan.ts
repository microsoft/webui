// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Zero-regex deterministic JS/TS source scanner for AOT capability verification.
 *
 * Distinguishes real runtime value imports of `@microsoft/webui-framework/aot.js`
 * (and `defineAotStaticHosts` named/namespace usage) from comments, strings,
 * nested template literals, regex literals after statement blocks, and erased
 * TypeScript `import type` / `type` / `interface` / `typeof` constructs.
 */

export interface AotCapabilityFlags {
  hasAotRuntime: boolean;
  hasAotStaticHosts: boolean;
}

const FRAMEWORK_SPECIFIER_PREFIX = "@microsoft/webui-framework/";

function isJsIdentChar(code: number): boolean {
  return (
    (code >= 48 && code <= 57) ||
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 95 ||
    code === 36
  );
}

type JsTokKind = "id" | "str" | "punct";
interface JsTok {
  readonly kind: JsTokKind;
  readonly value: string;
  readonly line: number;
}

const REGEX_PRECEDING_KEYWORDS = new Set([
  "return", "case", "throw", "typeof", "void", "in", "of", "new",
  "delete", "await", "yield", "else", "do", "instanceof", "export", "default",
]);
const CONTROL_PAREN_KEYWORDS = new Set(["if", "while", "for", "with", "catch"]);
const BLOCK_PRECEDING_KEYWORDS = new Set(["else", "do", "try", "finally"]);

function isExprEnd(tok: JsTok | undefined): boolean {
  if (!tok) return false;
  if (tok.kind === "str") return true;
  if (tok.kind === "id") return !REGEX_PRECEDING_KEYWORDS.has(tok.value);
  return tok.value === ")" || tok.value === "]" || tok.value === "}" || tok.value === "++p" || tok.value === "--p";
}

function canStartRegex(prev: JsTok | undefined): boolean {
  if (!prev) return true;
  if (prev.kind === "punct" && (prev.value === ")c" || prev.value === "}b")) return true;
  return !isExprEnd(prev);
}

function isBlockOpeningBrace(tokens: readonly JsTok[]): boolean {
  const prev = tokens[tokens.length - 1];
  if (!prev) return true;
  if (prev.kind === "punct") {
    return prev.value === ")c" || prev.value === ")f" || prev.value === ";" || prev.value === "{" || prev.value === "}b";
  }
  if (prev.kind === "id") {
    if (BLOCK_PRECEDING_KEYWORDS.has(prev.value)) return true;
    const prev2 = tokens[tokens.length - 2];
    if (prev2?.kind === "id" && (prev2.value === "class" || prev2.value === "extends")) {
      return true;
    }
  }
  return false;
}

function scanTemplateSegment(
  raw: string,
  start: number,
  state: { line: number },
  braceStack: Array<"block" | "expr" | "tpl">,
  tokens: JsTok[],
): number {
  let i = start;
  const len = raw.length;
  let val = "";
  const startLine = state.line;
  while (i < len) {
    const c = raw[i++];
    if (c === "\n") state.line++;
    if (c === "\\" && i < len) {
      const next = raw[i++];
      if (next === "\n") state.line++;
      val += next;
    } else if (c === "`") {
      tokens.push({ kind: "str", value: val, line: startLine });
      return i;
    } else if (c === "$" && i < len && raw[i] === "{") {
      i++;
      tokens.push({ kind: "str", value: val, line: startLine });
      tokens.push({ kind: "punct", value: "${", line: state.line });
      braceStack.push("tpl");
      return i;
    } else {
      val += c;
    }
  }
  tokens.push({ kind: "str", value: val, line: startLine });
  return i;
}

function tokenizeJs(raw: string): JsTok[] {
  const tokens: JsTok[] = [];
  const parenStack: Array<"ctrl" | "fn" | "expr"> = [];
  const braceStack: Array<"block" | "expr" | "tpl"> = [];
  const state = { line: 1 };
  let i = 0;
  const len = raw.length;
  while (i < len) {
    const code = raw.charCodeAt(i);
    if (code <= 32) {
      if (code === 10) state.line++;
      i++;
      continue;
    }
    const ch = raw[i];
    if (ch === "/" && i + 1 < len && raw[i + 1] === "/") {
      i += 2;
      while (i < len && raw[i] !== "\n") i++;
      continue;
    }
    if (ch === "/" && i + 1 < len && raw[i + 1] === "*") {
      i += 2;
      while (i + 1 < len && !(raw[i] === "*" && raw[i + 1] === "/")) {
        if (raw[i] === "\n") state.line++;
        i++;
      }
      i = Math.min(i + 2, len);
      continue;
    }
    if (ch === "/" && canStartRegex(tokens[tokens.length - 1])) {
      const startLine = state.line;
      i++;
      let inClass = false;
      while (i < len) {
        const c = raw[i++];
        if (c === "\\" && i < len) {
          if (raw[i] === "\n") state.line++;
          i++;
        } else if (c === "[") {
          inClass = true;
        } else if (c === "]") {
          inClass = false;
        } else if (c === "/" && !inClass) {
          break;
        } else if (c === "\n") {
          state.line++;
          break;
        }
      }
      while (i < len && isJsIdentChar(raw.charCodeAt(i))) i++;
      tokens.push({ kind: "str", value: "", line: startLine });
      continue;
    }
    if (ch === "'" || ch === '"') {
      const startLine = state.line;
      const quote = ch;
      let val = "";
      i++;
      while (i < len) {
        const c = raw[i++];
        if (c === "\n") state.line++;
        if (c === "\\" && i < len) {
          const next = raw[i++];
          if (next === "\n") state.line++;
          val += next;
        } else if (c === quote) {
          break;
        } else {
          val += c;
        }
      }
      tokens.push({ kind: "str", value: val, line: startLine });
      continue;
    }
    if (ch === "`") {
      i = scanTemplateSegment(raw, i + 1, state, braceStack, tokens);
      continue;
    }
    if (isJsIdentChar(code)) {
      const start = i++;
      while (i < len && isJsIdentChar(raw.charCodeAt(i))) i++;
      tokens.push({ kind: "id", value: raw.slice(start, i), line: state.line });
      continue;
    }
    if ((ch === "+" || ch === "-") && i + 1 < len && raw[i + 1] === ch) {
      const postfix = isExprEnd(tokens[tokens.length - 1]);
      tokens.push({ kind: "punct", value: postfix ? `${ch}${ch}p` : `${ch}${ch}`, line: state.line });
      i += 2;
      continue;
    }
    if (ch === "(") {
      const prev = tokens[tokens.length - 1];
      const prev2 = tokens[tokens.length - 2];
      if (prev?.kind === "id" && CONTROL_PAREN_KEYWORDS.has(prev.value)) {
        parenStack.push("ctrl");
      } else if (
        (prev?.kind === "id" && prev.value === "function")
        || (prev?.kind === "id" && prev2?.kind === "id" && prev2.value === "function")
      ) {
        parenStack.push("fn");
      } else {
        parenStack.push("expr");
      }
      tokens.push({ kind: "punct", value: "(", line: state.line });
      i++;
      continue;
    }
    if (ch === ")") {
      const kind = parenStack.pop() ?? "expr";
      tokens.push({ kind: "punct", value: kind === "ctrl" ? ")c" : kind === "fn" ? ")f" : ")", line: state.line });
      i++;
      continue;
    }
    if (ch === "{") {
      braceStack.push(isBlockOpeningBrace(tokens) ? "block" : "expr");
      tokens.push({ kind: "punct", value: "{", line: state.line });
      i++;
      continue;
    }
    if (ch === "}") {
      const kind = braceStack.pop() ?? "expr";
      if (kind === "tpl") {
        tokens.push({ kind: "punct", value: "}", line: state.line });
        i = scanTemplateSegment(raw, i + 1, state, braceStack, tokens);
      } else {
        tokens.push({ kind: "punct", value: kind === "block" ? "}b" : "}", line: state.line });
        i++;
      }
      continue;
    }
    tokens.push({ kind: "punct", value: ch, line: state.line });
    i++;
  }
  return tokens;
}

function isStmtBoundary(prev: JsTok | undefined): boolean {
  if (!prev) return true;
  if (prev.kind === "punct") {
    return prev.value === ";" || prev.value === "{" || prev.value === "}b" || prev.value === "}";
  }
  return prev.kind === "id" && (prev.value === "export" || prev.value === "declare");
}

function isTypeContinuation(tok: JsTok): boolean {
  if (tok.kind === "punct") {
    return tok.value === "|" || tok.value === "&" || tok.value === "." || tok.value === "?" || tok.value === ":" || tok.value === "=";
  }
  return tok.kind === "id" && (tok.value === "extends" || tok.value === "infer" || tok.value === "is" || tok.value === "keyof" || tok.value === "typeof");
}

function hasNamespaceAccessTok(tokens: readonly JsTok[], ns: string, member: string): boolean {
  const n = tokens.length;
  for (let i = 0; i + 2 < n; i++) {
    const tok = tokens[i];
    if (
      tok.kind === "id"
      && (tok.value === "type" || tok.value === "interface")
      && (isStmtBoundary(tokens[i - 1]) || (i > 0 && tokens[i - 1].line < tok.line))
      && tokens[i + 1]?.kind === "id"
    ) {
      let j = i + 2;
      if (tok.value === "interface") {
        let depth = 0;
        let sawBody = false;
        while (j < n) {
          const v = tokens[j].value;
          if (tokens[j].kind === "punct" && v === "{") { depth++; sawBody = true; }
          else if (tokens[j].kind === "punct" && (v === "}" || v === "}b")) {
            depth--;
            if (sawBody && depth <= 0) { j++; break; }
          }
          j++;
        }
        i = j - 1;
        continue;
      }
      let look = j;
      let angle = 0;
      while (look < n && look < j + 32) {
        const lt = tokens[look];
        if (lt.kind === "punct" && lt.value === "<") angle++;
        else if (lt.kind === "punct" && lt.value === ">") angle = Math.max(0, angle - 1);
        else if (angle === 0 && lt.kind === "punct" && lt.value === "=") break;
        else if (angle === 0 && lt.kind === "punct" && lt.value === ";") { look = n; break; }
        look++;
      }
      if (look < n && tokens[look].kind === "punct" && tokens[look].value === "=") {
        j = look + 1;
        let depth = 0;
        while (j < n) {
          const cur = tokens[j];
          const v = cur.value;
          if (cur.kind === "punct" && (v === "{" || v === "(" || v === "[" || v === "<")) depth++;
          else if (cur.kind === "punct" && (v === "}" || v === "}b" || v === ")" || v === ")c" || v === ")f" || v === "]" || v === ">")) {
            depth = Math.max(0, depth - 1);
          } else if (depth === 0 && cur.kind === "punct" && v === ";") {
            j++;
            break;
          } else if (
            depth === 0
            && j > look + 1
            && cur.line > tokens[j - 1].line
            && !isTypeContinuation(cur)
            && !isTypeContinuation(tokens[j - 1])
          ) {
            break;
          }
          j++;
        }
        i = j - 1;
        continue;
      }
    }

    if (
      tok.kind === "id" &&
      tok.value === ns &&
      tokens[i + 1].kind === "punct" &&
      tokens[i + 1].value === "." &&
      tokens[i + 2].kind === "id" &&
      tokens[i + 2].value === member
    ) {
      const prev = tokens[i - 1];
      if (prev?.kind === "id" && (prev.value === "typeof" || prev.value === "as" || prev.value === "satisfies")) {
        continue;
      }
      return true;
    }
  }
  return false;
}

export function scanAotSourceImports(raw: string, flags: AotCapabilityFlags): void {
  const aotPrefix = `${FRAMEWORK_SPECIFIER_PREFIX}aot.`;
  if (!raw.includes(aotPrefix)) return;
  const tokens = tokenizeJs(raw);
  const n = tokens.length;
  for (let i = 0; i < n; i++) {
    const tok = tokens[i];
    if (tok.kind !== "id" || tok.value !== "import") continue;
    if (i > 0 && tokens[i - 1].kind === "punct" && tokens[i - 1].value === ".") continue;
    let p = i + 1;
    if (p >= n) break;
    if (tokens[p].kind === "punct" && (tokens[p].value === "(" || tokens[p].value === ".")) {
      continue;
    }
    if (tokens[p].kind === "str") {
      if (tokens[p].value.startsWith(aotPrefix)) flags.hasAotRuntime = true;
      i = p;
      continue;
    }
    if (
      tokens[p].kind === "id" &&
      tokens[p].value === "type" &&
      p + 1 < n &&
      !(tokens[p + 1].kind === "id" && tokens[p + 1].value === "from") &&
      !(tokens[p + 1].kind === "punct" && tokens[p + 1].value === ",")
    ) {
      while (p < n && !(tokens[p].kind === "id" && tokens[p].value === "from" && p + 1 < n && tokens[p + 1].kind === "str")) {
        if (tokens[p].kind === "punct" && tokens[p].value === ";") break;
        p++;
      }
      i = p + 1 < n && tokens[p].kind === "id" && tokens[p].value === "from" ? p + 1 : p;
      continue;
    }
    const clauseStart = p;
    let fromIdx = -1;
    while (p < n) {
      if (tokens[p].kind === "punct" && tokens[p].value === ";") break;
      if (
        tokens[p].kind === "id" &&
        tokens[p].value === "from" &&
        p + 1 < n &&
        tokens[p + 1].kind === "str"
      ) {
        fromIdx = p;
        break;
      }
      p++;
    }
    if (fromIdx === -1) continue;
    const spec = tokens[fromIdx + 1].value;
    i = fromIdx + 1;
    if (!spec.startsWith(aotPrefix)) continue;

    let hasValueBinding = false;
    let j = clauseStart;
    while (j < fromIdx) {
      const t = tokens[j];
      if (t.kind === "punct" && t.value === "{") {
        j++;
        while (j < fromIdx && !(tokens[j].kind === "punct" && tokens[j].value === "}")) {
          if (tokens[j].kind === "punct" && tokens[j].value === ",") {
            j++;
            continue;
          }
          if (
            tokens[j].kind === "id" &&
            tokens[j].value === "type" &&
            j + 1 < fromIdx &&
            tokens[j + 1].kind === "id" &&
            tokens[j + 1].value !== "as"
          ) {
            while (j < fromIdx && !(tokens[j].kind === "punct" && (tokens[j].value === "," || tokens[j].value === "}"))) j++;
            continue;
          }
          if (tokens[j].kind === "id") {
            hasValueBinding = true;
            if (tokens[j].value === "defineAotStaticHosts") flags.hasAotStaticHosts = true;
          }
          while (j < fromIdx && !(tokens[j].kind === "punct" && (tokens[j].value === "," || tokens[j].value === "}"))) j++;
        }
        j++;
        continue;
      }
      if (
        t.kind === "punct" &&
        t.value === "*" &&
        j + 2 < fromIdx &&
        tokens[j + 1].kind === "id" &&
        tokens[j + 1].value === "as" &&
        tokens[j + 2].kind === "id"
      ) {
        hasValueBinding = true;
        if (hasNamespaceAccessTok(tokens, tokens[j + 2].value, "defineAotStaticHosts")) {
          flags.hasAotStaticHosts = true;
        }
        j += 3;
        continue;
      }
      if (t.kind === "id") hasValueBinding = true;
      j++;
    }
    if (hasValueBinding) flags.hasAotRuntime = true;
  }
}
