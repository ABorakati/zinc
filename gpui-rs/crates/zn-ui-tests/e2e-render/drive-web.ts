// Drives the browser edition of Zinc (wasm, canvas-drawn by GPUI) with Playwright and
// screenshots the native note editor. Run with Bun; see README.md.
//   bun drive-web.ts [baseUrl] [outDir]
const { chromium } = require('playwright');
const base = process.argv[2] ?? 'http://localhost:8765';
const out = process.argv[3] ?? '/tmp/zinc-ui-shots';
require('fs').mkdirSync(out, { recursive: true });

const b = await chromium.launch(); // DPR 2 does not work: the canvas layout shrinks to half size and mouse clicks stop landing, so DPR 1 at 1600x1100 is used.
// default flags: WebGPU is unavailable headless, GPUI falls back to WebGL2
const ctx = await b.newContext({ viewport: { width: 1600, height: 1100 }, deviceScaleFactor: 1 });
const p = await ctx.newPage();
const errors: string[] = [];
p.on('console', (m: any) => { if (m.type() === 'error') errors.push(m.text().slice(0, 300)); });
p.on('pageerror', (e: any) => errors.push('pageerror: ' + e.message));

const Z = 1; // logical -> viewport px
const wait = (ms: number) => p.waitForTimeout(ms);
const click = async (x: number, y: number) => { await p.mouse.move(x * Z, y * Z); await wait(150); await p.mouse.click(x * Z, y * Z); await wait(250); };
const press = async (k: string) => { await p.keyboard.press(k); await wait(120); };
const type = async (t: string) => { await p.keyboard.type(t); await wait(250); };
const insert = async (t: string) => { await p.keyboard.insertText(t); await wait(250); };
const shot = async (name: string) => { await p.screenshot({ path: `${out}/${name}.png`, scale: 'css' }); };
// Editor area of the item pane (right column), used for close-up shots.
const clip = { x: 1198 * Z, y: 380 * Z, width: 392 * Z, height: 560 * Z };
const shotEd = async (name: string) => { await p.screenshot({ path: `${out}/${name}.png`, clip, scale: 'css' }); };
// Select the k-th word (1-based) of the first paragraph with the keyboard.
const selWord = async (k: number) => {
  await press('Control+Home');
  for (let i = 0; i < k; i++) await press('Control+ArrowRight');
  await press('Control+ArrowLeft');
  await press('Control+Shift+ArrowRight');
};
// Toolbar buttons (CSS px, first two rows of the toolbar; stable while a panel is open below).
const T = { undo: [1239, 537], heading: [1328, 537], bold: [1393, 537], italic: [1419, 537], underline: [1445, 537],
  strike: [1471, 537], code: [1497, 537], sub: [1523, 537], sup: [1239, 563], textColor: [1273, 563],
  highlight: [1300, 563], link: [1326, 563], ul: [1361, 563], ol: [1387, 563], quote: [1413, 563], clear: [1448, 563] };
const tb = (k: keyof typeof T) => click(T[k][0], T[k][1]);
const swatch = (i: number) => click(1294 + 24 * i, 593); // palette strip: red, orange, yellow, green, purple, magenta, blue, gray

await p.goto(`${base}/?reset=1`);
await wait(14000);
await shot('00-library-start');

// 1. Settings > Experimental > Edit notes natively
await click(1573, 18); await wait(600);
await click(80, 564); await wait(600);
await shot('01-settings-experimental-off');
await click(1266, 249); await wait(500);
await shot('02-settings-experimental-on');

// 2. Library: select the item with a child note, open Notes tab, Add Note
await click(90, 19); await wait(800);
await click(780, 380); await click(782, 426); await wait(800);
await click(1356, 378); await wait(800);
await shot('03-item-notes-tab');
await click(1525, 996); await wait(1200);
await p.mouse.wheel(0, 600 * Z); await wait(600);
await shot('04-add-note-native-editor-empty');

// 3. Type
await click(1290, 610); // caret goes in by clicking on the first line (blank area below it does not focus)
await type('The quick brown fox jumps over the lazy dog');
await shotEd('05-typed-sentence');

// 4. Marks on single words
await selWord(2); await tb('bold');
await shotEd('06-bold-selected');
await selWord(3); await tb('italic');
await selWord(4); await tb('underline');
await selWord(5); await tb('sub');
await selWord(6); await tb('sup');
await selWord(7); await tb('textColor'); await shotEd('07-text-color-panel'); await swatch(0);
await selWord(8); await tb('highlight'); await shotEd('08-highlight-panel'); await swatch(2);
await press('End'); await press('ArrowRight');
await shotEd('09-marks-applied');

// 5. Heading + bullet list
await press('Control+End'); await press('Enter');
await type('A heading');
await tb('heading'); await shotEd('10-text-style-panel');
await click(1415, 593);
await press('Enter'); await type('First bullet');
await tb('ul'); await press('Enter'); await type('Second bullet');
await shotEd('11-heading-and-bullets');

// 6. Undo once
await tb('undo'); await shotEd('12-after-undo');

// 7. RTL paragraphs
await press('Control+End'); await press('Enter'); await press('Enter'); await press('Enter');
await insert('مرحبا بالعالم، هذه فقرة عربية للاختبار');
await press('Enter');
await insert('שלום עולם, זו פסקה בעברית לבדיקה');
await shotEd('13-arabic-hebrew');
await shot('14-full-light-with-editor');

// 8. Save, close, reopen
await click(1475, 504); await wait(1000);
await shotEd('15-saved-view');
await shot('16-after-save-full');

// 9. Dark theme
await click(1573, 18); await wait(600);
await click(80, 96); await wait(500);
await click(1194, 204); await wait(800);
await shot('17-settings-dark');
await click(90, 19); await wait(1000);
await shot('18-library-dark');
// 10. Close the editor and reopen the note (dark theme): the edits must have persisted
await click(1530, 504); await wait(800);
await shot('19-note-closed-dark');
await click(1522, 468); await wait(1200);
await shot('20-note-reopened-dark-full');
await shotEd('21-note-reopened-dark-editor');
// 11. Reload the page without ?reset=1 to see whether the note survives a restart
await p.goto(`${base}/`); await wait(14000);
await shot('22-after-page-reload');
console.log('console errors:', JSON.stringify(errors, null, 1));
await b.close();
