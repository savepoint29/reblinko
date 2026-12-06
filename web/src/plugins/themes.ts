/**
 * Safe declarative JSON/CSS theme specification and validator (ADR 0035).
 *
 * Themes may only set allowlisted CSS custom properties with strictly validated
 * color, length, or font-family values. Raw CSS rules, `url()`, `@import`,
 * `expression()`, braces, and semicolons are unconditionally rejected.
 */

export type ThemeMode = 'light' | 'dark' | 'auto';

export interface DeclarativeThemeManifest {
  id: string;
  name: string;
  description?: string;
  author?: string;
  mode?: ThemeMode;
  tokens: Record<string, string>;
}

export const ALLOWED_THEME_TOKENS: ReadonlySet<string> = new Set([
  '--background',
  '--secondbackground',
  '--foreground',
  '--card',
  '--card-foreground',
  '--primary',
  '--primary-foreground',
  '--secondary',
  '--secondary-foreground',
  '--muted',
  '--muted-foreground',
  '--accent',
  '--accent-foreground',
  '--destructive',
  '--destructive-foreground',
  '--border',
  '--input',
  '--ring',
  '--desc',
  '--hover',
  '--tag',
  '--header',
  '--popover',
  '--popover-foreground',
  '--radius',
  '--font-family',
]);

const THEME_ID_RE = /^[a-z0-9][a-z0-9._-]{0,47}$/;
const HEX_COLOR_RE = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;
const NUM = '[+-]?(?:\\d+\\.?\\d*|\\.\\d+)';
const NUM_OR_PCT = `${NUM}%?`;
const ANGLE = `${NUM}(?:deg|rad|grad|turn)?`;
const PCT = `${NUM}%`;
const RGB_COMMA_RE = new RegExp(
  `^(?:rgb|rgba)\\(\\s*${NUM_OR_PCT}\\s*,\\s*${NUM_OR_PCT}\\s*,\\s*${NUM_OR_PCT}(?:\\s*,\\s*${NUM_OR_PCT})?\\s*\\)$`,
  'i',
);
const RGB_SPACE_RE = new RegExp(
  `^(?:rgb|rgba)\\(\\s*${NUM_OR_PCT}\\s+${NUM_OR_PCT}\\s+${NUM_OR_PCT}(?:\\s*\\/\\s*${NUM_OR_PCT})?\\s*\\)$`,
  'i',
);
const HSL_COMMA_RE = new RegExp(
  `^(?:hsl|hsla)\\(\\s*${ANGLE}\\s*,\\s*${PCT}\\s*,\\s*${PCT}(?:\\s*,\\s*${NUM_OR_PCT})?\\s*\\)$`,
  'i',
);
const HSL_SPACE_RE = new RegExp(
  `^(?:hsl|hsla)\\(\\s*${ANGLE}\\s+${PCT}\\s+${PCT}(?:\\s*\\/\\s*${NUM_OR_PCT})?\\s*\\)$`,
  'i',
);
const OKLCH_RE = new RegExp(
  `^oklch\\(\\s*${NUM_OR_PCT}\\s+${NUM_OR_PCT}\\s+${ANGLE}(?:\\s*\\/\\s*${NUM_OR_PCT})?\\s*\\)$`,
  'i',
);
const LENGTH_RE = /^(?:0|[0-9]{1,3}(?:\.[0-9]{1,3})?(?:px|rem|em))$/;
const FONT_FAMILY_RE = /^[a-zA-Z0-9 ,"'_-]{1,120}$/;
const FORBIDDEN_VALUE_RE = /url\s*\(|@import|expression\s*\(|javascript:|[{};<>\\]/i;

function isValidFunctionalColor(value: string): boolean {
  const matchesGrammar =
    RGB_COMMA_RE.test(value) ||
    RGB_SPACE_RE.test(value) ||
    HSL_COMMA_RE.test(value) ||
    HSL_SPACE_RE.test(value) ||
    OKLCH_RE.test(value);
  if (!matchesGrammar) return false;
  if (typeof CSS !== 'undefined' && typeof CSS.supports === 'function') {
    return CSS.supports('color', value);
  }
  return true;
}

export interface ThemeValidationResult {
  ok: boolean;
  errors: string[];
  theme?: DeclarativeThemeManifest;
}

export function validateThemeTokenValue(token: string, rawValue: unknown): string | null {
  if (typeof rawValue !== 'string') {
    return `${token}: value must be a string`;
  }
  const value = rawValue.trim();
  if (!value || value.length > 128) {
    return `${token}: value must be 1..128 characters`;
  }
  if (FORBIDDEN_VALUE_RE.test(value)) {
    return `${token}: disallowed CSS syntax`;
  }
  if (token === '--radius') {
    return LENGTH_RE.test(value) ? null : `${token}: must be a safe length (e.g. 0.75rem or 12px)`;
  }
  if (token === '--font-family') {
    return FONT_FAMILY_RE.test(value)
      ? null
      : `${token}: contains unsupported font-family characters`;
  }
  if (HEX_COLOR_RE.test(value) || isValidFunctionalColor(value)) {
    return null;
  }
  return `${token}: must be a valid hex, rgb(), hsl(), or oklch() color`;
}

export function validateThemeManifest(input: unknown): ThemeValidationResult {
  const errors: string[] = [];
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return { ok: false, errors: ['Theme must be a JSON object'] };
  }
  const record = input as Record<string, unknown>;
  const id = typeof record.id === 'string' ? record.id.trim() : '';
  const name = typeof record.name === 'string' ? record.name.trim() : '';
  const description = typeof record.description === 'string' ? record.description.trim().slice(0, 200) : undefined;
  const author = typeof record.author === 'string' ? record.author.trim().slice(0, 80) : undefined;
  const mode = record.mode === undefined ? 'auto' : record.mode;

  if (!THEME_ID_RE.test(id)) {
    errors.push('id must be 1..48 lowercase letters, digits, ".", "_", or "-"');
  }
  if (!name || name.length > 64) {
    errors.push('name must be 1..64 characters');
  }
  if (mode !== 'light' && mode !== 'dark' && mode !== 'auto') {
    errors.push('mode must be "light", "dark", or "auto"');
  }

  const tokensObj = record.tokens;
  const normalizedTokens: Record<string, string> = {};
  if (!tokensObj || typeof tokensObj !== 'object' || Array.isArray(tokensObj)) {
    errors.push('tokens must be an object mapping allowlisted CSS variables to safe values');
  } else {
    const entries = Object.entries(tokensObj as Record<string, unknown>);
    if (entries.length > ALLOWED_THEME_TOKENS.size) {
      errors.push('too many theme tokens');
    }
    for (const [key, val] of entries) {
      if (!ALLOWED_THEME_TOKENS.has(key)) {
        errors.push(`unsupported theme token: ${key}`);
        continue;
      }
      const valueErr = validateThemeTokenValue(key, val);
      if (valueErr) {
        errors.push(valueErr);
      } else {
        normalizedTokens[key] = (val as string).trim();
      }
    }
  }

  if (errors.length > 0) {
    return { ok: false, errors };
  }

  return {
    ok: true,
    errors: [],
    theme: {
      id,
      name,
      description,
      author,
      mode: mode as ThemeMode,
      tokens: normalizedTokens,
    },
  };
}

export const BUILTIN_THEMES: readonly DeclarativeThemeManifest[] = [
  {
    id: 'default',
    name: 'Blinko Default',
    description: 'Standard Blinko light/dark palette.',
    author: 'Blinko',
    mode: 'auto',
    tokens: {},
  },
  {
    id: 'nord-frost',
    name: 'Nord Frost',
    description: 'Cool Arctic slate surfaces with glacier-blue accents.',
    author: 'Blinko',
    mode: 'dark',
    tokens: {
      '--background': '#2e3440',
      '--secondbackground': '#242933',
      '--card': '#3b4252',
      '--card-foreground': '#eceff4',
      '--foreground': '#eceff4',
      '--primary': '#88c0d0',
      '--primary-foreground': '#2e3440',
      '--muted': '#434c5e',
      '--muted-foreground': '#d8dee9',
      '--desc': '#a5b1c2',
      '--border': '#4c566a',
      '--hover': '#434c5e',
      '--tag': '#4c566a',
      '--radius': '0.75rem',
    },
  },
  {
    id: 'warm-paper',
    name: 'Warm Paper',
    description: 'Low-glare sepia parchment with terracotta accents for long-form writing.',
    author: 'Blinko',
    mode: 'light',
    tokens: {
      '--background': '#fbf7ef',
      '--secondbackground': '#f3ece0',
      '--card': '#fffdf8',
      '--card-foreground': '#2f261d',
      '--foreground': '#2f261d',
      '--primary': '#b45309',
      '--primary-foreground': '#fffdf8',
      '--muted': '#ebe2d3',
      '--muted-foreground': '#6b5b4b',
      '--desc': '#786756',
      '--border': '#dfd3c0',
      '--hover': '#efe6d8',
      '--tag': '#efe4d0',
      '--radius': '0.625rem',
    },
  },
  {
    id: 'emerald-ink',
    name: 'Emerald Ink',
    description: 'Deep charcoal workspace paired with crisp emerald highlights.',
    author: 'Blinko',
    mode: 'dark',
    tokens: {
      '--background': '#111816',
      '--secondbackground': '#0b100e',
      '--card': '#17211e',
      '--card-foreground': '#e6f4ef',
      '--foreground': '#e6f4ef',
      '--primary': '#10b981',
      '--primary-foreground': '#06281e',
      '--muted': '#1f2e29',
      '--muted-foreground': '#a7c4ba',
      '--desc': '#86a89c',
      '--border': '#253832',
      '--hover': '#1e2c27',
      '--tag': '#1d362d',
      '--radius': '0.75rem',
    },
  },
];

export function renderThemeCss(theme: DeclarativeThemeManifest): string {
  const checked = validateThemeManifest(theme);
  if (!checked.ok || !checked.theme) {
    throw new Error(`Invalid theme manifest: ${checked.errors.join('; ')}`);
  }
  const declarations = Object.entries(checked.theme.tokens)
    .map(([key, value]) => `  ${key}: ${value};`)
    .join('\n');
  if (!declarations) {
    return '';
  }
  return `:root, .dark {\n${declarations}\n}\n`;
}

const THEME_STYLE_SELECTOR = 'style[data-blinko-theme="true"]';

export function clearAppliedTheme(): void {
  if (typeof document === 'undefined') return;
  document.querySelectorAll(THEME_STYLE_SELECTOR).forEach((el) => el.remove());
}

export function applyThemeManifest(theme: DeclarativeThemeManifest): void {
  if (typeof document === 'undefined') return;
  const css = renderThemeCss(theme);
  clearAppliedTheme();
  if (!css) return;
  const style = document.createElement('style');
  style.dataset.blinkoTheme = 'true';
  style.dataset.themeId = theme.id;
  style.textContent = css;
  document.head.appendChild(style);
}
