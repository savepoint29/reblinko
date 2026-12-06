const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('../web/node_modules/typescript');

function loadTs(relPath) {
  const full = path.join(__dirname, '..', relPath);
  const src = fs.readFileSync(full, 'utf8');
  const transpiled = ts.transpileModule(src, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const mod = { exports: {} };
  vm.runInNewContext(transpiled, { exports: mod.exports, module: mod });
  return mod.exports;
}

const themes = loadTs('web/src/plugins/themes.ts');

// 1. All built-in presets pass strict validation and generate clean CSS
for (const preset of themes.BUILTIN_THEMES) {
  const res = themes.validateThemeManifest(preset);
  assert.equal(res.ok, true, `built-in preset ${preset.id} must validate: ${res.errors}`);
  const css = themes.renderThemeCss(preset);
  if (preset.id === 'default') {
    assert.equal(css, '');
  } else {
    assert.ok(css.startsWith(':root, .dark {\n'), `expected :root block for ${preset.id}`);
    assert.ok(!css.includes('url(') && !css.includes('@import'));
  }
}

// 2. Valid custom theme with hex/rgb/hsl/oklch/radius/font validates cleanly
const good = themes.validateThemeManifest({
  id: 'solarized-custom',
  name: 'Solarized Custom',
  mode: 'light',
  tokens: {
    '--background': '#fdf6e3',
    '--card': 'rgb(253 246 227 / 95%)',
    '--foreground': 'rgba(15, 23, 42, 0.9)',
    '--primary': 'hsl(205, 69%, 49%)',
    '--secondary': 'hsl(205 69% 49% / 0.5)',
    '--accent': 'oklch(0.7 0.15 160)',
    '--border': 'oklch(70% 0.15 160deg / 80%)',
    '--radius': '0.5rem',
    '--font-family': '"Inter", sans-serif',
  },
});
assert.equal(good.ok, true, `valid custom theme rejected: ${good.errors}`);

// 3. CSS injection vectors, unknown tokens, and malformed color functions are unconditionally rejected
const attacks = [
  { id: 'bad1', name: 'Bad 1', tokens: { '--background': 'url(https://evil.example/x)' } },
  { id: 'bad2', name: 'Bad 2', tokens: { '--background': '#fff; } body { display: none' } },
  { id: 'bad3', name: 'Bad 3', tokens: { '--background': 'expression(alert(1))' } },
  { id: 'bad4', name: 'Bad 4', tokens: { '--background': '@import "https://evil.example/a.css"' } },
  { id: 'bad5', name: 'Bad 5', tokens: { '--unlisted-var': '#ffffff' } },
  { id: 'bad6', name: 'Bad 6', tokens: { '--radius': 'calc(100vh)' } },
  { id: 'UPPER_BAD', name: 'Bad 7', tokens: { '--background': '#ffffff' } },
  { id: 'bad-rgb-1', name: 'Bad RGB 1', tokens: { '--primary': 'rgb(1)' } },
  { id: 'bad-rgb-2', name: 'Bad RGB 2', tokens: { '--primary': 'rgb(255, 0)' } },
  { id: 'bad-rgb-3', name: 'Bad RGB 3', tokens: { '--primary': 'rgb(255 0, 0)' } },
  { id: 'bad-hsl-1', name: 'Bad HSL 1', tokens: { '--primary': 'hsl(205, 69, 49)' } },
  { id: 'bad-oklch-1', name: 'Bad OKLCH 1', tokens: { '--primary': 'oklch(0.7)' } },
  { id: 'bad-oklch-2', name: 'Bad OKLCH 2', tokens: { '--primary': 'oklch(0.7, 0.15, 160)' } },
];
for (const bad of attacks) {
  const res = themes.validateThemeManifest(bad);
  assert.equal(res.ok, false, `malicious or invalid theme ${bad.id} must be rejected`);
}

console.log('declarative theme validation and security tests passed');
