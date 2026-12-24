export type SyntaxTokenKind =
  | "plain"
  | "comment"
  | "keyword"
  | "string"
  | "number"
  | "function"
  | "type"
  | "constant"
  | "property"
  | "attribute"
  | "operator"
  | "punctuation"
  | "tag";

export interface SyntaxToken {
  kind: SyntaxTokenKind;
  text: string;
}

const MAX_HIGHLIGHT_LINE_BYTES = 4096;

type LanguageId =
  | "rust"
  | "typescript"
  | "javascript"
  | "python"
  | "go"
  | "c"
  | "json"
  | "yaml"
  | "toml"
  | "shell"
  | "css"
  | "html"
  | "sql"
  | "plain";

interface LanguageSpec {
  id: LanguageId;
  keywords: Set<string>;
  constants: Set<string>;
  types: Set<string>;
  lineComments: string[];
  blockComment: [string, string] | null;
  strings: { quote: string; multiline?: boolean }[];
  allowBacktickTemplate?: boolean;
  allowAttributes?: "hash-bracket" | "at" | "none";
  isMarkup?: boolean;
  isJson?: boolean;
  isYaml?: boolean;
  isCss?: boolean;
}

const RUST_KEYWORDS = new Set([
  "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
  "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match",
  "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
  "struct", "super", "trait", "type", "unsafe", "use", "where", "while",
]);
const RUST_CONSTANTS = new Set(["true", "false", "Some", "None", "Ok", "Err"]);
const RUST_TYPES = new Set([
  "bool", "char", "str", "String", "usize", "isize",
  "u8", "u16", "u32", "u64", "u128",
  "i8", "i16", "i32", "i64", "i128",
  "f32", "f64", "Vec", "Option", "Result", "Box", "Arc", "Rc",
  "HashMap", "HashSet", "BTreeMap", "BTreeSet", "Path", "PathBuf",
]);

const JS_KEYWORDS = new Set([
  "as", "async", "await", "break", "case", "catch", "class", "const",
  "continue", "debugger", "default", "delete", "do", "else", "enum", "export",
  "extends", "finally", "for", "from", "function", "get", "if", "implements",
  "import", "in", "instanceof", "interface", "keyof", "let", "new", "of",
  "private", "protected", "public", "readonly", "return", "set", "static",
  "super", "switch", "this", "throw", "try", "type", "typeof", "var", "void",
  "while", "with", "yield", "declare", "namespace", "abstract", "override",
  "satisfies",
]);
const JS_CONSTANTS = new Set(["true", "false", "null", "undefined", "NaN", "Infinity"]);
const JS_TYPES = new Set([
  "string", "number", "boolean", "bigint", "symbol", "object", "any",
  "unknown", "never", "void", "Record", "Array", "Promise", "Map", "Set",
  "Partial", "Required", "Readonly", "Pick", "Omit", "Exclude", "Extract",
]);

const PY_KEYWORDS = new Set([
  "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
  "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
  "import", "in", "is", "lambda", "match", "case", "nonlocal", "not", "or",
  "pass", "raise", "return", "try", "while", "with", "yield",
]);
const PY_CONSTANTS = new Set(["True", "False", "None"]);
const PY_TYPES = new Set([
  "int", "float", "str", "bool", "list", "dict", "set", "tuple", "bytes",
  "object", "Any", "Optional", "List", "Dict", "Set", "Tuple", "Union",
]);

const GO_KEYWORDS = new Set([
  "break", "case", "chan", "const", "continue", "default", "defer", "else",
  "fallthrough", "for", "func", "go", "goto", "if", "import", "interface",
  "map", "package", "range", "return", "select", "struct", "switch", "type",
  "var",
]);
const GO_CONSTANTS = new Set(["true", "false", "nil", "iota"]);
const GO_TYPES = new Set([
  "bool", "byte", "complex64", "complex128", "error", "float32", "float64",
  "int", "int8", "int16", "int32", "int64", "rune", "string",
  "uint", "uint8", "uint16", "uint32", "uint64", "uintptr", "any",
]);

const C_KEYWORDS = new Set([
  "auto", "break", "case", "class", "const", "constexpr", "continue", "default",
  "do", "else", "enum", "extern", "for", "goto", "if", "inline", "namespace",
  "new", "delete", "operator", "private", "protected", "public", "return",
  "sizeof", "static", "struct", "switch", "template", "this", "throw", "try",
  "catch", "typedef", "typename", "union", "using", "virtual", "volatile",
  "while",
]);
const C_CONSTANTS = new Set(["true", "false", "NULL", "nullptr"]);
const C_TYPES = new Set([
  "bool", "char", "double", "float", "int", "long", "short", "signed",
  "unsigned", "void", "size_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t",
  "int8_t", "int16_t", "int32_t", "int64_t",
]);

const SH_KEYWORDS = new Set([
  "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done",
  "case", "esac", "in", "function", "select", "return", "exit", "local",
  "export", "readonly", "unset", "source", "trap", "break", "continue",
]);
const SH_CONSTANTS = new Set(["true", "false"]);

const SQL_KEYWORDS = new Set([
  "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET",
  "DELETE", "CREATE", "TABLE", "ALTER", "DROP", "INDEX", "VIEW", "JOIN",
  "INNER", "LEFT", "RIGHT", "OUTER", "FULL", "CROSS", "ON", "AS", "AND", "OR",
  "NOT", "IS", "IN", "EXISTS", "BETWEEN", "LIKE", "ORDER", "BY", "GROUP",
  "HAVING", "LIMIT", "OFFSET", "UNION", "ALL", "DISTINCT", "CASE", "WHEN",
  "THEN", "ELSE", "END", "PRIMARY", "KEY", "FOREIGN", "REFERENCES", "UNIQUE",
  "DEFAULT", "BEGIN", "COMMIT", "ROLLBACK", "WITH", "RECURSIVE", "PRAGMA",
]);
const SQL_CONSTANTS = new Set(["NULL", "TRUE", "FALSE"]);
const SQL_TYPES = new Set([
  "INTEGER", "INT", "BIGINT", "TEXT", "VARCHAR", "CHAR", "BLOB", "REAL",
  "FLOAT", "DOUBLE", "NUMERIC", "BOOLEAN", "DATE", "TIMESTAMP", "JSON",
]);

const CSS_KEYWORDS = new Set([
  "important", "from", "to", "not", "and", "only", "screen", "print",
  "all", "prefers-color-scheme", "prefers-reduced-motion",
]);

const LANGUAGE_SPECS: Record<Exclude<LanguageId, "plain">, LanguageSpec> = {
  rust: {
    id: "rust",
    keywords: RUST_KEYWORDS,
    constants: RUST_CONSTANTS,
    types: RUST_TYPES,
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }],
    allowAttributes: "hash-bracket",
  },
  typescript: {
    id: "typescript",
    keywords: JS_KEYWORDS,
    constants: JS_CONSTANTS,
    types: JS_TYPES,
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowBacktickTemplate: true,
    allowAttributes: "at",
  },
  javascript: {
    id: "javascript",
    keywords: JS_KEYWORDS,
    constants: JS_CONSTANTS,
    types: JS_TYPES,
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowBacktickTemplate: true,
    allowAttributes: "at",
  },
  python: {
    id: "python",
    keywords: PY_KEYWORDS,
    constants: PY_CONSTANTS,
    types: PY_TYPES,
    lineComments: ["#"],
    blockComment: null,
    strings: [
      { quote: '"""', multiline: true },
      { quote: "'''", multiline: true },
      { quote: '"' },
      { quote: "'" },
    ],
    allowAttributes: "at",
  },
  go: {
    id: "go",
    keywords: GO_KEYWORDS,
    constants: GO_CONSTANTS,
    types: GO_TYPES,
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowBacktickTemplate: true,
    allowAttributes: "none",
  },
  c: {
    id: "c",
    keywords: C_KEYWORDS,
    constants: C_CONSTANTS,
    types: C_TYPES,
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowAttributes: "none",
  },
  json: {
    id: "json",
    keywords: new Set(),
    constants: new Set(["true", "false", "null"]),
    types: new Set(),
    lineComments: [],
    blockComment: null,
    strings: [{ quote: '"' }],
    allowAttributes: "none",
    isJson: true,
  },
  yaml: {
    id: "yaml",
    keywords: new Set(),
    constants: new Set(["true", "false", "null", "yes", "no"]),
    types: new Set(),
    lineComments: ["#"],
    blockComment: null,
    strings: [{ quote: '"' }, { quote: "'" }],
    allowAttributes: "none",
    isYaml: true,
  },
  toml: {
    id: "toml",
    keywords: new Set(),
    constants: new Set(["true", "false"]),
    types: new Set(),
    lineComments: ["#"],
    blockComment: null,
    strings: [
      { quote: '"""', multiline: true },
      { quote: "'''", multiline: true },
      { quote: '"' },
      { quote: "'" },
    ],
    allowAttributes: "none",
    isYaml: true,
  },
  shell: {
    id: "shell",
    keywords: SH_KEYWORDS,
    constants: SH_CONSTANTS,
    types: new Set(),
    lineComments: ["#"],
    blockComment: null,
    strings: [{ quote: '"' }, { quote: "'" }],
    allowAttributes: "none",
  },
  css: {
    id: "css",
    keywords: CSS_KEYWORDS,
    constants: new Set(["inherit", "initial", "unset", "none", "auto", "transparent"]),
    types: new Set(),
    lineComments: ["//"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowAttributes: "at",
    isCss: true,
  },
  html: {
    id: "html",
    keywords: new Set(),
    constants: new Set(),
    types: new Set(),
    lineComments: [],
    blockComment: ["<!--", "-->"],
    strings: [{ quote: '"' }, { quote: "'" }],
    allowAttributes: "none",
    isMarkup: true,
  },
  sql: {
    id: "sql",
    keywords: SQL_KEYWORDS,
    constants: SQL_CONSTANTS,
    types: SQL_TYPES,
    lineComments: ["--"],
    blockComment: ["/*", "*/"],
    strings: [{ quote: "'" }, { quote: '"' }],
    allowAttributes: "none",
  },
};

const EXT_TO_LANG: Record<string, LanguageId> = {
  rs: "rust",
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  py: "python",
  pyi: "python",
  go: "go",
  c: "c",
  h: "c",
  cc: "c",
  cpp: "c",
  cxx: "c",
  hpp: "c",
  json: "json",
  jsonc: "json",
  yaml: "yaml",
  yml: "yaml",
  toml: "toml",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  fish: "shell",
  css: "css",
  scss: "css",
  less: "css",
  html: "html",
  htm: "html",
  xml: "html",
  svg: "html",
  sql: "sql",
};

const HINT_TO_LANG: Record<string, LanguageId> = {
  rust: "rust",
  rs: "rust",
  typescript: "typescript",
  ts: "typescript",
  tsx: "typescript",
  javascript: "javascript",
  js: "javascript",
  jsx: "javascript",
  python: "python",
  py: "python",
  go: "go",
  golang: "go",
  c: "c",
  cpp: "c",
  "c++": "c",
  json: "json",
  jsonc: "json",
  yaml: "yaml",
  yml: "yaml",
  toml: "toml",
  shell: "shell",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  css: "css",
  scss: "css",
  less: "css",
  html: "html",
  xml: "html",
  svg: "html",
  sql: "sql",
};

export function detectSyntaxLanguage(language: string | undefined, filePath: string): LanguageId {
  if (language) {
    const mapped = HINT_TO_LANG[language.trim().toLowerCase()];
    if (mapped) return mapped;
  }
  const base = filePath.split(/[\\/]/).pop() ?? filePath;
  const dot = base.lastIndexOf(".");
  if (dot >= 0 && dot < base.length - 1) {
    const ext = base.slice(dot + 1).toLowerCase();
    return EXT_TO_LANG[ext] ?? "plain";
  }
  return "plain";
}

interface MultiLineState {
  inBlockComment: boolean;
  inStringQuote: string | null;
}

function pushToken(tokens: SyntaxToken[], kind: SyntaxTokenKind, text: string): void {
  if (!text) return;
  const last = tokens[tokens.length - 1];
  if (last && last.kind === kind) {
    last.text += text;
  } else {
    tokens.push({ kind, text });
  }
}

function isIdentStart(ch: string): boolean {
  return (
    (ch >= "a" && ch <= "z") ||
    (ch >= "A" && ch <= "Z") ||
    ch === "_" ||
    ch === "$"
  );
}

function isIdentPart(ch: string): boolean {
  return isIdentStart(ch) || (ch >= "0" && ch <= "9");
}

function isDigit(ch: string): boolean {
  return ch >= "0" && ch <= "9";
}

function isHexDigit(ch: string): boolean {
  return (
    isDigit(ch) ||
    (ch >= "a" && ch <= "f") ||
    (ch >= "A" && ch <= "F")
  );
}

function isPascalCase(word: string): boolean {
  return word.length >= 2 && word[0] >= "A" && word[0] <= "Z" && /[a-z]/.test(word);
}

function isAllCapsConst(word: string): boolean {
  return word.length >= 2 && /^[A-Z][A-Z0-9_]+$/.test(word);
}

function nextNonSpaceChar(line: string, from: number): string {
  for (let i = from; i < line.length; i++) {
    const ch = line[i];
    if (ch !== " " && ch !== "\t") return ch;
  }
  return "";
}

function tokenizeLine(
  line: string,
  spec: LanguageSpec,
  state: MultiLineState
): SyntaxToken[] {
  if (line.length === 0) return [];
  if (line.length > MAX_HIGHLIGHT_LINE_BYTES) {
    return [{ kind: "plain", text: line }];
  }

  const tokens: SyntaxToken[] = [];
  const len = line.length;
  let i = 0;

  // Continue active block comment
  if (state.inBlockComment && spec.blockComment) {
    const [, close] = spec.blockComment;
    const endIdx = line.indexOf(close);
    if (endIdx === -1) {
      pushToken(tokens, "comment", line);
      return tokens;
    }
    pushToken(tokens, "comment", line.slice(0, endIdx + close.length));
    i = endIdx + close.length;
    state.inBlockComment = false;
  }

  // Continue active multiline string
  if (state.inStringQuote) {
    const q = state.inStringQuote;
    const start = i;
    while (i < len) {
      if (line[i] === "\\" && q !== "'''" && q !== '"""') {
        i += 2;
        continue;
      }
      if (line.startsWith(q, i)) {
        i += q.length;
        state.inStringQuote = null;
        break;
      }
      i += 1;
    }
    pushToken(tokens, "string", line.slice(start, Math.min(i, len)));
    if (state.inStringQuote) return tokens;
  }

  // Handle YAML/TOML leading key or section header
  if (spec.isYaml) {
    const trimmedStart = line.search(/\S/);
    if (trimmedStart >= 0 && line[trimmedStart] === "[" && spec.id === "toml") {
      const endBracket = line.indexOf("]", trimmedStart);
      if (endBracket > trimmedStart) {
        if (trimmedStart > 0) pushToken(tokens, "plain", line.slice(0, trimmedStart));
        pushToken(tokens, "type", line.slice(trimmedStart, endBracket + 1));
        i = endBracket + 1;
      }
    }
  }

  while (i < len) {
    const ch = line[i];

    // Whitespace
    if (ch === " " || ch === "\t") {
      const start = i;
      while (i < len && (line[i] === " " || line[i] === "\t")) i++;
      pushToken(tokens, "plain", line.slice(start, i));
      continue;
    }

    // Block comment start
    if (spec.blockComment && line.startsWith(spec.blockComment[0], i)) {
      const [open, close] = spec.blockComment;
      const closeIdx = line.indexOf(close, i + open.length);
      if (closeIdx === -1) {
        pushToken(tokens, "comment", line.slice(i));
        state.inBlockComment = true;
        break;
      }
      pushToken(tokens, "comment", line.slice(i, closeIdx + close.length));
      i = closeIdx + close.length;
      continue;
    }

    // Line comment start
    let matchedLineComment = false;
    for (const marker of spec.lineComments) {
      if (line.startsWith(marker, i)) {
        // Avoid treating CSS hex colors or Rust #[attr] as comments
        if (spec.id === "rust" && marker === "#") continue;
        pushToken(tokens, "comment", line.slice(i));
        i = len;
        matchedLineComment = true;
        break;
      }
    }
    if (matchedLineComment) break;

    // Rust attributes #[...] / #![...]
    if (
      spec.allowAttributes === "hash-bracket" &&
      ch === "#" &&
      (line[i + 1] === "[" || (line[i + 1] === "!" && line[i + 2] === "["))
    ) {
      const closeIdx = line.indexOf("]", i);
      if (closeIdx !== -1) {
        pushToken(tokens, "attribute", line.slice(i, closeIdx + 1));
        i = closeIdx + 1;
        continue;
      }
    }

    // @decorators / @media / @import
    if (spec.allowAttributes === "at" && ch === "@" && i + 1 < len && isIdentStart(line[i + 1])) {
      const start = i;
      i++;
      while (i < len && (isIdentPart(line[i]) || (spec.isCss && line[i] === "-"))) i++;
      pushToken(tokens, spec.isCss ? "keyword" : "attribute", line.slice(start, i));
      continue;
    }

    // HTML/XML tags
    if (spec.isMarkup && ch === "<") {
      const start = i;
      i++;
      if (line[i] === "/" || line[i] === "!" || line[i] === "?") i++;
      if (i < len && isIdentStart(line[i])) {
        while (i < len && (isIdentPart(line[i]) || line[i] === "-" || line[i] === ":")) i++;
        pushToken(tokens, "tag", line.slice(start, i));
        continue;
      }
      pushToken(tokens, "punctuation", line.slice(start, i));
      continue;
    }

    // Strings (including Python triple quotes)
    let matchedString = false;
    for (const sSpec of spec.strings) {
      if (line.startsWith(sSpec.quote, i)) {
        const q = sSpec.quote;
        const start = i;
        i += q.length;
        let closed = false;
        while (i < len) {
          if (line[i] === "\\" && !sSpec.multiline) {
            i += 2;
            continue;
          }
          if (line.startsWith(q, i)) {
            i += q.length;
            closed = true;
            break;
          }
          i++;
        }
        if (!closed && sSpec.multiline) {
          state.inStringQuote = q;
        }
        const text = line.slice(start, Math.min(i, len));
        if (spec.isJson && nextNonSpaceChar(line, i) === ":") {
          pushToken(tokens, "property", text);
        } else {
          pushToken(tokens, "string", text);
        }
        matchedString = true;
        break;
      }
    }
    if (matchedString) continue;

    // Backtick template strings
    if (spec.allowBacktickTemplate && ch === "`") {
      const start = i;
      i++;
      let closed = false;
      while (i < len) {
        if (line[i] === "\\") {
          i += 2;
          continue;
        }
        if (line[i] === "`") {
          i++;
          closed = true;
          break;
        }
        i++;
      }
      if (!closed) {
        state.inStringQuote = "`";
      }
      pushToken(tokens, "string", line.slice(start, Math.min(i, len)));
      continue;
    }

    // CSS hex colors
    if (spec.isCss && ch === "#" && i + 1 < len && isHexDigit(line[i + 1])) {
      const start = i;
      i++;
      while (i < len && isHexDigit(line[i])) i++;
      pushToken(tokens, "number", line.slice(start, i));
      continue;
    }

    // Numbers
    if (isDigit(ch) || (ch === "." && i + 1 < len && isDigit(line[i + 1]))) {
      const start = i;
      if (ch === "0" && (line[i + 1] === "x" || line[i + 1] === "X")) {
        i += 2;
        while (i < len && (isHexDigit(line[i]) || line[i] === "_")) i++;
      } else if (ch === "0" && (line[i + 1] === "b" || line[i + 1] === "B")) {
        i += 2;
        while (i < len && (line[i] === "0" || line[i] === "1" || line[i] === "_")) i++;
      } else {
        while (i < len && (isDigit(line[i]) || line[i] === "_")) i++;
        if (line[i] === "." && i + 1 < len && isDigit(line[i + 1])) {
          i++;
          while (i < len && (isDigit(line[i]) || line[i] === "_")) i++;
        }
        if (line[i] === "e" || line[i] === "E") {
          i++;
          if (line[i] === "+" || line[i] === "-") i++;
          while (i < len && isDigit(line[i])) i++;
        }
      }
      // Numeric suffix (e.g. u64, f32, px, rem, %)
      while (i < len && isIdentStart(line[i])) i++;
      pushToken(tokens, "number", line.slice(start, i));
      continue;
    }

    // Shell variable $FOO
    if (spec.id === "shell" && ch === "$" && i + 1 < len && (isIdentStart(line[i + 1]) || line[i + 1] === "{")) {
      const start = i;
      i++;
      if (line[i] === "{") {
        const end = line.indexOf("}", i);
        i = end !== -1 ? end + 1 : len;
      } else {
        while (i < len && isIdentPart(line[i])) i++;
      }
      pushToken(tokens, "property", line.slice(start, i));
      continue;
    }

    // Identifiers, keywords, types, functions, properties
    if (isIdentStart(ch)) {
      const start = i;
      i++;
      while (
        i < len &&
        (isIdentPart(line[i]) || ((spec.isCss || spec.isYaml) && line[i] === "-"))
      ) {
        i++;
      }
      const word = line.slice(start, i);
      const lookup = spec.id === "sql" ? word.toUpperCase() : word;
      const next = nextNonSpaceChar(line, i);

      if (spec.keywords.has(lookup)) {
        pushToken(tokens, "keyword", word);
      } else if (spec.constants.has(lookup)) {
        pushToken(tokens, "constant", word);
      } else if (spec.types.has(lookup)) {
        pushToken(tokens, "type", word);
      } else if (spec.isYaml && (next === ":" || next === "=")) {
        pushToken(tokens, "property", word);
      } else if (spec.isCss && next === ":") {
        pushToken(tokens, "property", word);
      } else if (spec.isMarkup && next === "=") {
        pushToken(tokens, "attribute", word);
      } else if (next === "(" || (spec.id === "rust" && line[i] === "!")) {
        pushToken(tokens, "function", word);
      } else if (isAllCapsConst(word)) {
        pushToken(tokens, "constant", word);
      } else if (isPascalCase(word)) {
        pushToken(tokens, "type", word);
      } else {
        pushToken(tokens, "plain", word);
      }
      continue;
    }

    // Operators and punctuation
    if ("+-*/%=<>!&|^~?:".includes(ch)) {
      pushToken(tokens, "operator", ch);
      i++;
      continue;
    }

    if ("(){}[],.;".includes(ch)) {
      pushToken(tokens, "punctuation", ch);
      i++;
      continue;
    }

    pushToken(tokens, "plain", ch);
    i++;
  }

  return tokens;
}

export function tokenizeLines(
  lines: string[],
  language: string | undefined,
  filePath: string
): SyntaxToken[][] {
  const langId = detectSyntaxLanguage(language, filePath);
  if (langId === "plain") {
    return lines.map((line) => (line ? [{ kind: "plain", text: line }] : []));
  }
  const spec = LANGUAGE_SPECS[langId];
  const state: MultiLineState = { inBlockComment: false, inStringQuote: null };
  return lines.map((line) => tokenizeLine(line, spec, state));
}
