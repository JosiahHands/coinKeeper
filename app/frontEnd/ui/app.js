// coinKeeper's window. Everything shown comes from the Rust side (app/frontEnd/gui.rs): `state`
// is polled four times a second, settings edits go back as small patches, the live view comes
// one picture per `live_frame` call. No build step, no libraries.
'use strict';

const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** K: fixed data from `init`. S: the settings. snap: the last `state`. */
let K = null;
let S = null;
let snap = null;
let tab = 'dashboard';

// ---- formatting (as gui.rs) ----

/** 1,284 / 12.9K / 4.2M */
function compact(n) {
  n = Math.max(0, Math.floor(n));
  if (n < 10_000) return n.toLocaleString('en-US');
  if (n < 1e6) return (n / 1e3).toFixed(1) + 'K';
  if (n < 1e9) return (n / 1e6).toFixed(1) + 'M';
  return (n / 1e9).toFixed(1) + 'B';
}

/** "45 s", "2 min", "1 min 30 s", "1 h 5 min" */
function fmtDuration(s) {
  if (s < 60) return `${s} s`;
  if (s < 3600) return s % 60 === 0 ? `${s / 60} min` : `${Math.floor(s / 60)} min ${s % 60} s`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}

/** An Auto test length: "30 min", "1 h", "24 h". */
const fmtEvery = (mins) => (mins < 60 ? `${mins} min` : `${Math.floor(mins / 60)} h`);
const pct = (v) => (v === 0 ? 'Never' : `${v}%`);

// ---- elements ----

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k === 'style') el.style.cssText = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    el.append(kid instanceof Node ? kid : String(kid));
  }
  return el;
}

/** Updates run on every new state and every edit: each control keeps itself in step. */
const binders = [];
const bind = (f) => (binders.push(f), f);
function refresh() {
  if (!S || !snap) return;
  for (const f of binders) {
    try {
      f();
    } catch (e) {
      console.error(e);
    }
  }
}

/** Replace `el`'s children only when `key` changed (so hover and clicks aren't lost). */
function renderIf(el, key, build) {
  const k = JSON.stringify(key);
  if (el._key === k) return;
  el._key = k;
  el.replaceChildren(...[build()].flat().filter(Boolean));
}

// ---- settings: read, edit, send ----

const get = (path) => path.split('.').reduce((o, k) => (o == null ? o : o[k]), S);
let chain = Promise.resolve();
let inflight = 0;
let lastEdit = 0;

/** Run `cmd` after every earlier edit (so they land in order); it answers with the state. */
function edit(cmd, args) {
  inflight++;
  lastEdit = Date.now();
  chain = chain
    .then(() => invoke(cmd, args))
    .then((s) => {
      // The last edit on its way: its answer is the settings as Rust has them.
      if (inflight === 1 && s && s.settings) {
        S = s.settings;
        take(s);
      }
    })
    .catch((e) => console.error(cmd, e))
    .finally(() => inflight--);
  refresh();
}

function set(path, value) {
  const keys = path.split('.');
  let o = S;
  for (const k of keys.slice(0, -1)) o = o[k];
  o[keys.at(-1)] = value;
  let patch = value;
  for (const k of [...keys].reverse()) patch = { [k]: patch };
  edit('patch_settings', { patch });
}

/** A new state from Rust. While an edit is on its way, the page's own settings stay. */
function take(s) {
  snap = s;
  if (inflight === 0 && Date.now() - lastEdit > 400) S = s.settings;
  refresh();
  render();
}

// ---- setting controls ----

function check(path, label) {
  const inp = h('input', { type: 'checkbox', onchange: () => set(path, inp.checked) });
  bind(() => (inp.checked = !!get(path)));
  return label ? h('label', { class: 'opt' }, inp, label) : inp;
}

/** A whole-number box, clamped to min..max. */
function number(path, min, max, opts = {}) {
  const inp = h('input', { type: 'number', min, max, step: opts.step || 1 });
  inp.addEventListener('change', () => {
    let v = Math.round(Number(inp.value));
    if (!Number.isFinite(v)) v = min;
    v = Math.min(max, Math.max(min, v));
    inp.value = v;
    set(path, v);
  });
  bind(() => {
    if (document.activeElement !== inp) inp.value = get(path);
  });
  return h('span', { style: 'display:flex;align-items:center;gap:6px' }, inp, opts.suffix && h('span', { class: 'suffix', text: opts.suffix }));
}

/** A slider (optionally logarithmic) with its value shown by `fmt`. */
function slider(path, min, max, opts = {}) {
  const N = 1000;
  const log = !!opts.log;
  const fmt = opts.fmt || String;
  const toPos = (v) => (log ? Math.round((N * Math.log(v / min)) / Math.log(max / min)) : v);
  const fromPos = (p) => (log ? Math.round(min * Math.pow(max / min, p / N)) : Number(p));
  const inp = h('input', { type: 'range', min: log ? 0 : min, max: log ? N : max, step: 1 });
  const out = h('span', { class: 'range-val' });
  const paint = (v) => {
    out.textContent = fmt(v);
    const lo = Number(inp.min);
    const hi = Number(inp.max);
    inp.style.setProperty('--fill', `${((toPos(v) - lo) / (hi - lo)) * 100}%`);
  };
  inp.addEventListener('input', () => {
    const v = fromPos(inp.value);
    paint(v);
    set(path, v);
  });
  bind(() => {
    const v = get(path);
    if (!(document.activeElement === inp && Date.now() - lastEdit < 1000)) inp.value = toPos(v);
    paint(v);
  });
  return h('span', { style: 'display:flex;align-items:center;gap:8px' }, inp, out);
}

/** A dropdown of `options` ({value, name}). */
function select(path, options) {
  const el = h('select', { onchange: () => set(path, options[el.selectedIndex].value) }, options.map((o) => h('option', { text: o.name })));
  bind(() => {
    const i = options.findIndex((o) => same(o.value, get(path)));
    if (i >= 0 && el.selectedIndex !== i) el.selectedIndex = i;
  });
  return el;
}

/** A checkbox for one value in a list setting. */
function listCheck(path, value, label) {
  const inp = h('input', {
    type: 'checkbox',
    onchange: () => {
      const list = (get(path) || []).filter((v) => !same(v, value));
      if (inp.checked) list.push(value);
      set(path, list);
    },
  });
  bind(() => (inp.checked = (get(path) || []).some((v) => same(v, value))));
  return h('label', { class: 'opt' }, inp, label);
}

/** Selectable cards, one per choice: {value, title, text, enabled}. */
function modes(path, opts) {
  return h(
    'div',
    { class: 'modes' },
    opts.map((o) => {
      const radio = h('input', { type: 'radio', tabindex: '-1' });
      const note = h('span', { class: 'hint', text: 'Not available yet' });
      const text = h('div', { class: 'hint' });
      const card = h('div', { class: 'mode' }, h('div', { class: 'mode-head' }, radio, o.title, note), text);
      card.addEventListener('click', () => {
        if (!card.classList.contains('off') && !card.closest('fieldset:disabled')) set(path, o.value);
      });
      bind(() => {
        const on = same(get(path), o.value);
        const enabled = o.enabled ? o.enabled() : true;
        card.classList.toggle('on', on);
        card.classList.toggle('off', !enabled);
        radio.checked = on;
        note.hidden = enabled;
        text.textContent = typeof o.text === 'function' ? o.text() : o.text;
      });
      return card;
    }),
  );
}

function textOf(t) {
  const el = h('div', { class: 'hint' });
  if (typeof t === 'function') bind(() => (el.textContent = t()));
  else el.textContent = t;
  return el;
}

/** A label with a muted explanation on the left and its controls on the right. */
const row = (label, help, ...controls) =>
  h('div', { class: 'row' }, h('div', { class: 'row-text' }, h('div', { text: label }), textOf(help)), h('div', { class: 'row-ctl' }, ...controls));

const card = (title, sub, ...kids) =>
  h('div', { class: 'card' }, title && h('div', { class: 'card-head' }, h('div', { class: 'grow' }, h('div', { class: 'card-title', text: title }), sub && h('div', { class: 'card-sub', text: sub }))), ...kids);

/** Greyed out (and not editable) unless `cond`. */
function group(cond, ...kids) {
  const fs = h('fieldset', {}, ...kids);
  bind(() => (fs.disabled = !cond()));
  return fs;
}

/** Shown only while `cond`. */
function showIf(cond, ...kids) {
  const el = h('div', {}, ...kids);
  bind(() => (el.hidden = !cond()));
  return el;
}

const pageTitle = (title, sub) => [h('div', { class: 'page-title', text: title }), h('div', { class: 'page-sub', text: sub })];

// ---- tabs ----

function show(t) {
  tab = t;
  for (const b of $('tabs').children) b.classList.toggle('on', b.dataset.tab === t);
  for (const p of ['dashboard', 'stats', 'basic', 'advanced']) $(`page-${p}`).hidden = p !== t;
  $('main').scrollTop = 0;
  render();
  if (t === 'stats') loadStats();
}

// ---- Basic tab ----

function buildBasic() {
  const scope = ['selling', 'market', 'timing', 'building'];
  const full = h('input', {
    type: 'checkbox',
    onchange: () => set('auto_scope', Object.fromEntries(scope.map((k) => [k, full.checked]))),
  });
  bind(() => (full.checked = scope.every((k) => S.auto_scope[k])));
  const autoStatus = h('span');
  bind(() => (autoStatus.textContent = snap.auto_status));

  const trading = () => S.trade_mode !== 'Off';
  const mayUpgrade = () => (S.build_mode === 'Settings' ? S.build_upgrades : snap.may_upgrade);

  $('page-basic').append(
    h(
      'div',
      { class: 'settings stack' },
      h('div', {}, pageTitle('Basic settings', 'The few things most players want to set.')),

      card(
        'Who sets these',
        null,
        modes('tuning', [
          { value: 'Manual', title: 'Manual', text: 'The settings stay as you set them. The defaults already play well.' },
          { value: 'Auto', title: 'Auto', text: "Tries one small change at a time and keeps it only when the gold per hour proves it better twice in a row (Welch's t-test)." },
        ]),
        group(
          () => S.tuning === 'Auto',
          row('Correct at most every', 'How long each test of a change runs. Longer tests are surer.', select('auto_every_mins', K.auto_every.map((m) => ({ value: m, name: fmtEvery(m) })))),
          row('Auto may change', 'Full access lets it change everything below. It never spends gems.', h('label', { class: 'opt' }, full, 'Full access')),
          h(
            'div',
            { class: 'sub-opts' },
            check('auto_scope.selling', 'Selling: when to surcharge and discount'),
            check('auto_scope.market', 'Market: whether to visit it, which requests to fill'),
            check('auto_scope.timing', 'Timing: the wait after each click'),
            check('auto_scope.building', 'Building: furniture and shop additions'),
          ),
        ),
        h('div', { class: 'hint', style: 'margin-top:8px' }, autoStatus, ' ', h('a', { text: 'See the stats', onclick: () => show('stats') })),
      ),

      card(
        'How it plays',
        null,
        modes('mode', [
          { value: 'Idle', title: 'Idle', text: "Plays while you're away from the PC and pauses the moment you touch the mouse or keyboard." },
          {
            value: 'Background',
            title: 'Background',
            enabled: () => !snap.background.reason,
            text: () => snap.background.reason || snap.background.style,
          },
        ]),
        group(
          () => S.mode === 'Idle',
          row("Start playing after you've been away for", 'How long the mouse and keyboard must be untouched before the bot takes over.', slider('idle_after_secs', 10, 1800, { log: true, fmt: fmtDuration })),
        ),
      ),

      card(
        'Customers',
        null,
        row(
          'Surcharge when energy is at least',
          () => (S.surcharge_at_energy_pct === 0 ? 'Never surcharge: always sell at the normal price.' : `Charge extra when energy is at least ${S.surcharge_at_energy_pct}% of max.`),
          slider('surcharge_at_energy_pct', 0, 100, { fmt: pct }),
        ),
        row(
          'Discount when energy is below',
          () => (S.discount_below_energy_pct === 0 ? 'Never discount.' : `Sell at a discount to refill energy when it's below ${S.discount_below_energy_pct}% of max.`),
          slider('discount_below_energy_pct', 0, 100, { fmt: pct }),
        ),
      ),

      card(
        'Market',
        null,
        row('Visit the market', 'Once the shop is big enough, the bot also makes trips to the market.', check('use_market')),
        group(
          () => S.use_market,
          row('Starting at shop level', "The market isn't worth it (or unlocked) before this level.", number('market_level', 1, 100)),
          row("Fill buyers' requests paying at least", "Requests for items you have are filled for gold (never gems) only when they pay this much of the item's value. Auto may change it.", number('request_min_pct', 100, 1000, { suffix: '% of value' })),
          row('Keep at least', 'For customers: a request is filled, and an offer put up, only with this many of the item left after.', number('market_keep', 0, 1000, { suffix: 'of each item' })),
          row('Sell the last one to a generous buyer', `A request paying at least ${K.request_last_x}x the item's value may take what you keep for customers (they rarely pay that much).`, check('request_sell_last')),
          row('Price offers at', 'Every free trade slot gets the stack worth most, as many as one offer takes, for 12 hours, priced at this much of its base value (gold only; at most 3x). Auto may change it.', slider('market_markup_pct', K.markup[0], K.markup[1], { fmt: (v) => `${v}% of base` })),
          row('Only list offers worth at least', "The whole offer, after the market's tax: a cheap stack would hold a trade slot for 12 hours for little. 0 = any.", number('market_min_listing', 0, 100_000_000, { step: 500, suffix: 'gold' })),
          row('Buy trade slots costing up to', "With gold only (never gems), within Building's spending limits below, and only while every slot is in use. 0 = never.", number('market_slot_max_price', 0, 1_000_000_000, { step: 10_000, suffix: 'gold' })),
        ),
      ),

      buildTrading(trading),
      buildBuilding(mayUpgrade),

      card(
        'Stop hotkey',
        null,
        row(
          'Stop the bot from anywhere with',
          "Works even while Shop Titans is in front. The key is only taken while the bot plays.",
          select('stop_hotkey', [...K.stop_hotkeys.map((k) => ({ value: k, name: k })), { value: '', name: 'Off' }]),
        ),
      ),

      card(
        'Defaults',
        null,
        h('div', { class: 'muted', text: 'Put every play setting here and on the Advanced tab back to the tuned defaults. Kept: where the game is, Idle or Background, and Manual or Auto.' }),
        h('button', { class: 'btn', style: 'margin-top:8px', text: 'Reset to default', onclick: () => edit('reset', { which: 'default' }) }),
      ),
    ),
  );
}

/** Trading for profit: buy on the market, sell again for more. */
function buildTrading(trading) {
  const help = () =>
    ({
      Off: 'No buying to sell again. Selling your own stock and filling requests (Market, above) go on.',
      Manual: 'The bot buys and sells again by your rules below.',
      Auto: 'Pick how much risk to take; the bot sets every limit itself.',
    })[S.trade_mode];
  return card(
    'Trading',
    `Buys on the market to sell again for more, after the ${K.trade_tax_pct}% tax. Gold always; gems only if you allow it. Never real money.`,
    row('Trade for profit', help, select('trade_mode', K.trade_modes)),
    showIf(
      () => S.trade_mode === 'Auto',
      modes(
        'trade_risk',
        K.risks.map((r) => ({ value: r.value, title: r.name, text: r.text })),
      ),
      h('div', { class: 'hint', style: 'margin:-4px 0 10px', text: 'Like stocks: higher risk aims at more gold, and can lose more.' }),
    ),
    showIf(
      () => S.trade_mode === 'Manual',
      row('Tie up at most', 'Gold in items bought and not sold yet, all trades together.', slider('trade_rules.budget_pct', 1, 100, { fmt: (v) => `${v}% of gold` })),
      row('Spend at most on one trade', 'Of the gold on hand.', slider('trade_rules.per_trade_pct', 1, 50, { fmt: (v) => `${v}% of gold` })),
      row('Buy only at a profit of at least', `Selling at the price the market usually asks, after the ${K.trade_tax_pct}% tax.`, slider('trade_rules.min_profit_pct', 1, 200, { fmt: (v) => `${v}%` })),
      row('Pay at most for one item', '0 = no limit.', number('trade_rules.max_unit_price', 0, 1_000_000_000, { step: 1000, suffix: 'gold' })),
      row('Sell at a loss after', '0 = never sell under what it cost.', number('trade_rules.cut_loss_hours', 0, 720, { suffix: 'h unsold' })),
      row("Stop for the day after losing", "Of the gold the day began with. Nothing more is bought until tomorrow.", slider('trade_rules.daily_loss_pct', 1, 50, { fmt: (v) => `${v}%` })),
      itemsRow(),
    ),
    group(
      trading,
      row('Trade with gems too', 'Only gems you already have: coinKeeper never buys gems and never spends real money.', check('trade_gems')),
      group(() => S.trade_gems, row('Spend at most', 'Gems a day on trades. 0 = none at all.', number('trade_gem_cap', 0, 100_000, { suffix: 'gems a day' }))),
      row('Use outside item data', "The game's official item spreadsheet (base values), to judge prices besides what the bot reads on the market.", check('trade_outside_data')),
    ),
  );
}

/** Manual trading's item list: names as the market shows them, separated by commas. */
function itemsRow() {
  const inp = h('input', { type: 'text', placeholder: 'Any item' });
  inp.addEventListener('change', () =>
    set(
      'trade_rules.items',
      inp.value
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  );
  bind(() => {
    if (document.activeElement !== inp) inp.value = S.trade_rules.items.join(', ');
  });
  return h('div', { class: 'row' }, h('div', { class: 'row-text' }, h('div', { text: 'Only trade these items' }), textOf('Names as the market shows them, separated by commas. Empty = any item.')), h('div', { class: 'row-ctl' }, inp));
}

/** What the bot may build (furniture upgrades and shop expansions) and how it decides. */
function buildBuilding(mayUpgrade) {
  const help = () =>
    ({
      Off: 'Build nothing.',
      Settings: 'Upgrade and expand as set below.',
      List: "Only what's on your list below.",
      Auto: 'Whatever scores best for its price (Auto tunes the budget).',
    })[S.build_mode];
  return card(
    'Building',
    'Furniture upgrades and shop expansions, paid in gold. Never gems.',
    row('Decide by', help, select('build_mode', K.build_modes)),
    showIf(
      () => S.build_mode !== 'Off',
      row('Spend at most', 'Of the gold on hand, on any one upgrade or expansion.', slider('build_max_pct', 1, 50, { fmt: (v) => `${v}%` })),
      row('Always keep', 'Never build below this much gold.', number('build_keep_gold', 0, 1_000_000_000, { step: 10_000, suffix: 'gold' })),
      showIf(
        () => S.build_mode === 'Settings',
        row('Upgrade furniture', 'One piece at a time.', check('build_upgrades')),
        row('Expand the shop', 'More room for furniture (takes most of a day).', check('build_expand')),
        group(() => S.build_upgrades, textOf('Upgrade only these kinds (none ticked = every kind):'), h('div', { class: 'wrap-opts' }, K.furniture.map((f) => listCheck('build_prefer', f.value, f.name)))),
      ),
      showIf(() => S.build_mode === 'List', textOf("The bot builds only what's ticked here."), K.build_tasks.map((t) => listCheck('build_list', t.value, t.name))),
      showIf(
        () => S.build_mode === 'Auto',
        textOf('Builds whatever scores best: displays first, then trunks and bins, the cheaper the better. With Auto on (and Building in its scope) it also tests how much gold one build may take, and keeps what earns more.'),
      ),
      h('div', { style: 'height:8px' }),
      group(
        mayUpgrade,
        row(
          'Look for upgrades every',
          'Finding furniture means tapping the shop floor, which can move the camera off the counter, so the bot looks only now and then.',
          select('upgrade_every_hours', K.upgrade_every.map((hrs) => ({ value: hrs, name: fmtEvery(hrs * 60) }))),
        ),
      ),
    ),
  );
}

// ---- Advanced tab ----

function buildAdvanced() {
  let useLocal = S.game_path != null;
  const path = h('input', { type: 'text', placeholder: K.game_hint });
  path.value = S.game_path || '';
  const sendPath = () => {
    const p = path.value.trim();
    set('game_path', useLocal && p ? p : null);
  };
  path.addEventListener('input', sendPath);
  const radio = (local, label) => {
    const r = h('input', { type: 'radio', name: 'game' });
    r.checked = useLocal === local;
    r.addEventListener('change', () => {
      useLocal = local;
      path.disabled = !local;
      sendPath();
    });
    return h('label', { class: 'opt' }, r, label);
  };
  path.disabled = !useLocal;
  const found = h('div', { class: 'small', style: 'margin-top:6px;display:flex;gap:6px' });
  bind(() => {
    const c = snap.checks;
    renderIf(found, [c.location_ok, c.location], () => [h('span', { class: c.location_ok ? '' : 'bad', style: c.location_ok ? 'color:var(--good)' : '', text: c.location_ok ? '✔' : '✖' }), h('span', { class: 'muted', text: c.location })]);
  });

  $('page-advanced').append(
    h(
      'div',
      { class: 'settings stack' },
      h('div', {}, pageTitle('Advanced settings', 'Fine-tuning. The defaults work for most players.')),
      card('Game location', null, radio(false, 'Steam (found automatically)'), radio(true, 'A copy on this PC:'), path, found),
      card(
        'Timing',
        null,
        row('Look at the screen every', 'How often the bot checks the game while waiting for something to happen. Lower reacts faster but uses more CPU.', number('tick_ms', 10, 100, { step: 10, suffix: 'ms' })),
        row('Wait after each click', 'Gives the game time to react before the next look.', number('click_delay_ms', 0, 5000, { step: 5, suffix: 'ms' })),
        row('Random extra wait, up to', "Added to each click so the timing isn't robotic.", number('click_jitter_ms', 0, 2000, { step: 5, suffix: 'ms' })),
        row('Give the game this long to open', 'After launching Shop Titans, wait this long for its window before giving up.', number('launch_timeout_secs', 15, 900, { suffix: 's' })),
        row(
          'Restart the game if stuck for',
          "If the screen doesn't change for this long, restart Shop Titans. It's also restarted when nothing gets done (no sale, craft, collect...) for 10 minutes, however much the bot clicks. 0 = never.",
          number('stuck_restart_secs', 0, 3600, { suffix: 's' }),
        ),
      ),
      card(
        'Screen reading',
        null,
        row(
          'Frozen-screen tolerance',
          'How much (0-255 per colour channel) a pixel may flicker while the game still counts as frozen, for "Restart the game if stuck". Raise it if animations stop the game from ever counting as stuck.',
          number('pixel_tolerance', 0, 128),
        ),
      ),
      card(
        'Settings file',
        null,
        h('div', { class: 'mono small muted selectable', text: K.settings_path }),
        h(
          'div',
          { style: 'display:flex;gap:8px;flex-wrap:wrap;margin-top:8px' },
          h('button', { class: 'btn', text: 'Reset timing and screen reading', onclick: () => edit('reset', { which: 'advanced' }) }),
          h('button', { class: 'btn', text: 'Open settings folder', onclick: () => invoke('open_folder', { which: 'settings' }) }),
          h('button', {
            class: 'btn',
            text: 'Show getting started again',
            onclick: () => {
              set('setup_done', false);
              show('dashboard');
            },
          }),
        ),
      ),
    ),
  );
}

// ---- dashboard ----

function buildDashboard() {
  $('go').addEventListener('click', () => edit('start_stop'));
  $('set-location').addEventListener('click', () => show('advanced'));
  $('copy-log').addEventListener('click', () => copy(snap.log.join('\n')));
  $('open-record').addEventListener('click', () => invoke('open_folder', { which: 'record' }));
  $('boxes').addEventListener('change', drawLive);
  const tiles = (el, n) => {
    for (let i = 0; i < n; i++) el.append(h('div', { class: 'tile' }, h('div', { class: 'k' }), h('div', { class: 'v' })));
  };
  tiles($('tiles'), snap.tiles.length);
  tiles($('hud'), snap.hud.length);
}

function fillTiles(el, list) {
  list.forEach(([k, v], i) => {
    const t = el.children[i];
    if (!t) return;
    t.children[0].textContent = k;
    t.children[0].title = k;
    t.children[1].textContent = v;
  });
}

async function copy(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const t = h('textarea', { style: 'position:fixed;opacity:0' });
    t.value = text;
    document.body.append(t);
    t.select();
    document.execCommand('copy');
    t.remove();
  }
}

/** A status dot, or a spinner while something is on its way. */
function setDot(el, tone, busy) {
  el.className = `${busy ? 'spinner' : 'dot'} tone-${tone}`;
}

function renderDashboard() {
  const st = snap.status;
  setDot($('status-dot'), st.tone, st.launching || st.stopping);
  $('status-title').textContent = st.title;
  $('status-detail').textContent = st.detail;
  $('clock').textContent = snap.clock || '';
  renderIf($('needs'), snap.needs_player, () => snap.needs_player.map((t) => h('div', { class: 'warn', text: t })));
  $('set-location').hidden = !st.game_not_found;

  const go = $('go');
  go.disabled = st.stopping;
  go.classList.toggle('stop', st.active && !st.stopping);
  go.textContent = st.stopping ? 'Stopping...' : st.active ? '■  Stop' : '▶  Start';

  renderIf($('hotkey-line'), [snap.hotkey_error, S.stop_hotkey], () =>
    snap.hotkey_error ? h('span', { class: 'warn', text: snap.hotkey_error }) : S.stop_hotkey ? h('span', { class: 'muted' }, 'Stop from anywhere with ', h('span', { class: 'key', text: S.stop_hotkey })) : null,
  );
  $('notice').textContent = snap.notice || '';

  const chips = [S.mode === 'Idle' ? 'Idle mode' : 'Background mode'];
  if (S.tuning === 'Auto') chips.push('Auto tuning');
  if (S.surcharge_at_energy_pct > 0) chips.push(`Surcharge at ${S.surcharge_at_energy_pct}% energy`);
  if (S.use_market) chips.push(`Market from level ${S.market_level}`);
  if (S.trade_mode === 'Manual') chips.push('Trading by my rules');
  if (S.trade_mode === 'Auto') chips.push(`Trading, ${S.trade_risk.toLowerCase()} risk`);
  renderIf($('chips'), chips, () => [...chips.map((c) => h('span', { class: 'chip', text: c })), h('a', { class: 'small', text: 'Change', onclick: () => show('basic') })]);

  fillTiles($('tiles'), snap.tiles);
  fillTiles($('hud'), snap.hud);
  $('energy-val').textContent = snap.energy == null ? '—' : `${snap.energy}%`;
  $('energy').style.width = `${snap.energy == null ? 0 : Math.min(100, snap.energy)}%`;
  $('foot').textContent = snap.foot;

  renderLog();
  if (snap.live.session !== live.session && !snap.live.has) {
    live.session = snap.live.session;
    live.bmp = null;
    drawLive();
  }
  renderSetup();
}

function renderLog() {
  const el = $('log');
  const log = snap.log;
  const key = `${log.length}|${log.at(-1) || ''}|${log[0] || ''}`;
  if (el._key === key) return;
  el._key = key;
  const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
  el.textContent = log.length ? log.join('\n') : '';
  if (!log.length) el.append(h('span', { class: 'muted', text: 'Nothing yet. Each thing the bot does is listed here.' }));
  if (atBottom) el.scrollTop = el.scrollHeight;
  $('copy-log').hidden = !log.length;
}

/** First-run checklist. Shown until dismissed, and again whenever a check fails. */
function renderSetup() {
  const el = $('setup');
  const c = snap.checks;
  const first = !S.setup_done;
  el.hidden = !(first || !c.all_ok);
  if (el.hidden) return;
  const mac = K.os === 'macos';
  const key = [first, c, S.idle_after_secs, S.stop_hotkey];
  renderIf(el, key, () => {
    const out = [h('div', { class: 'card-head' }, h('div', { class: 'grow' }, h('div', { class: 'card-title', text: first ? 'Getting started' : 'Needs attention' }), h('div', { class: 'card-sub', text: first ? 'A quick check before your first run' : 'Fix this before pressing Start' })))];
    const checkRow = (kind, title, detail) =>
      h('div', { class: 'check' }, h('div', { class: `icon ${kind}`, text: { ok: '✔', bad: '✖', info: 'ℹ' }[kind] }), h('div', {}, h('div', { class: 'title', text: title }), h('div', { class: 'detail', text: detail })));
    const buttons = (...b) => h('div', { class: 'indent' }, ...b);
    if (c.game_error) {
      out.push(checkRow('bad', 'Shop Titans not found', c.game_error));
      out.push(buttons(h('button', { class: 'btn', text: 'Set game location', onclick: () => show('advanced') }), h('button', { class: 'btn', text: 'Check again', onclick: () => edit('recheck') })));
    } else if (first) {
      out.push(checkRow('ok', 'Shop Titans found', c.game_found));
    }
    if (mac) {
      if (!c.screen_recording || first) {
        const ok = c.screen_recording;
        out.push(checkRow(ok ? 'ok' : 'bad', 'Screen Recording', ok ? 'Allowed, so coinKeeper can see the game.' : 'coinKeeper needs this to see the game. Allow it, then quit and reopen coinKeeper.'));
        if (!ok) out.push(buttons(h('button', { class: 'btn', text: 'Allow Screen Recording', onclick: () => invoke('mac_allow', { which: 'screen' }) })));
      }
      if (!c.accessibility || first) {
        const ok = c.accessibility;
        out.push(checkRow(ok ? 'ok' : 'bad', 'Accessibility', ok ? 'Allowed, so coinKeeper can click in the game.' : 'coinKeeper needs this to click in the game. Turn coinKeeper on in the list.'));
        if (!ok) out.push(buttons(h('button', { class: 'btn', text: 'Open Accessibility settings', onclick: () => invoke('mac_allow', { which: 'accessibility' }) })));
      }
    }
    if (first) {
      const away = fmtDuration(S.idle_after_secs);
      out.push(checkRow('info', "Plays while you're away", `Idle mode uses your mouse, so it waits until you've left the PC alone for ${away}, and stops clicking the moment you come back. Background mode plays while you use the PC.`));
      if (S.stop_hotkey) out.push(checkRow('info', `Press ${S.stop_hotkey} to stop it from anywhere`, 'Even while Shop Titans is in front. Change the key under Basic.'));
      out.push(h('div', { class: 'hint', style: 'margin:4px 0 10px', text: "Using a bot is against Shop Titans' terms of service and can get your account banned. Use it at your own risk." }));
      out.push(h('div', { style: 'display:flex;gap:8px' }, h('button', { class: 'btn gold', style: 'height:32px', text: 'Got it', onclick: () => set('setup_done', true) }), h('button', { class: 'btn', style: 'height:32px', text: 'Basic settings', onclick: () => show('basic') })));
    }
    return out;
  });
}

// ---- live view ----

const BOXES = ['#338ced', '#e76624', '#00a888', '#d28e05', '#e24d8b', '#0aac23', '#9887ef', '#eb6263'];
/** Each kind of thing keeps its colour (the same hash as before). */
function boxColor(label) {
  let h32 = 0;
  for (const b of new TextEncoder().encode(label)) h32 = (Math.imul(h32, 31) + b) >>> 0;
  return BOXES[h32 % BOXES.length];
}

const live = { session: -1, id: -1, bmp: null, boxes: [], w: 0, h: 0 };

/** Ask for each next picture as soon as the last one is drawn (the bot makes 30 a second). */
async function liveLoop() {
  for (;;) {
    if (document.hidden || tab !== 'dashboard') {
      await sleep(200);
      continue;
    }
    let buf;
    try {
      buf = await invoke('live_frame', { session: Math.max(0, live.session), after: live.id < 0 ? null : live.id });
    } catch (e) {
      console.error(e);
      await sleep(500);
      continue;
    }
    // Raw bytes over Tauri's IPC protocol; a plain array if it fell back to messages.
    const bytes = buf instanceof ArrayBuffer ? new Uint8Array(buf) : Uint8Array.from(buf || []);
    if (bytes.length < 4) continue;
    try {
      const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
      const head = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + n)));
      const bmp = await createImageBitmap(new Blob([bytes.subarray(4 + n)], { type: 'image/jpeg' }));
      if (live.bmp) live.bmp.close();
      Object.assign(live, { session: head.session, id: head.id, bmp, boxes: head.boxes, w: head.w, h: head.h });
      drawLive();
    } catch (e) {
      console.error(e);
      await sleep(100);
    }
  }
}

function drawLive() {
  const canvas = $('live');
  const has = !!live.bmp;
  canvas.hidden = !has;
  $('live-empty').hidden = has;
  $('boxes-opt').hidden = !has;
  $('live-count').textContent = has ? `${live.boxes.length} thing${live.boxes.length === 1 ? '' : 's'} recognized in the last look` : '';
  if (!has) return;
  const dpr = window.devicePixelRatio || 1;
  const cw = canvas.parentElement.clientWidth;
  const ch = Math.round((cw * live.h) / live.w);
  if (canvas.width !== Math.round(cw * dpr) || canvas.height !== Math.round(ch * dpr)) {
    canvas.width = Math.round(cw * dpr);
    canvas.height = Math.round(ch * dpr);
  }
  const g = canvas.getContext('2d');
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.imageSmoothingQuality = 'high';
  g.drawImage(live.bmp, 0, 0, cw, ch);
  if (!$('boxes').checked) return;
  const k = cw / live.w;
  g.font = '11px "Segoe UI", system-ui, sans-serif';
  g.textBaseline = 'top';
  for (const [label, [x, y, w, bh]] of live.boxes) {
    const c = boxColor(label);
    g.strokeStyle = c;
    g.lineWidth = 2;
    g.beginPath();
    g.roundRect(x * k - 1, y * k - 1, w * k + 2, bh * k + 2, 3);
    g.stroke();
    const tw = g.measureText(label).width + 8;
    const ty = Math.max(0, y * k - 17);
    g.fillStyle = c;
    g.beginPath();
    g.roundRect(x * k - 2, ty, tw, 15, 3);
    g.fill();
    g.fillStyle = '#fff';
    g.fillText(label, x * k + 2, ty + 1);
  }
}

// ---- Stats tab ----

let range = 'day';
let statsTimer = 0;

function buildStats() {
  const ranges = [
    ['day', '24 hours'],
    ['week', '7 days'],
    ['month', '30 days'],
    ['all', 'All'],
  ];
  const bar = h(
    'div',
    { class: 'ranges' },
    ranges.map(([r, label]) =>
      h('button', {
        'data-range': r,
        class: r === range ? 'on' : '',
        text: label,
        onclick: () => {
          range = r;
          for (const b of bar.children) b.classList.toggle('on', b.dataset.range === r);
          loadStats();
        },
      }),
    ),
  );
  $('page-stats').append(...pageTitle('Stats', 'How the shop does over time, in Manual and Auto alike: recorded every 5 minutes of play.'), bar, h('div', { id: 'stats-body', class: 'stack' }));
}

async function loadStats() {
  clearTimeout(statsTimer);
  if (tab !== 'stats') return;
  try {
    renderStats(await invoke('stats_page', { range }));
  } catch (e) {
    console.error(e);
  }
  statsTimer = setTimeout(loadStats, 5000);
}

function renderStats(p) {
  const body = $('stats-body');
  if (!p.played) {
    body.replaceChildren(card(null, null, h('div', { class: 'muted', text: 'No stats for this time yet. Press Start on the dashboard: the first point shows after 5 minutes of play.' })));
    return;
  }
  const tiles = h('div', { class: 'tiles' }, p.tiles.map(([k, v]) => h('div', { class: 'tile' }, h('div', { class: 'k', text: k }), h('div', { class: 'v', text: v }))));
  const out = [card(null, null, tiles, p.trend && h('div', { class: 'hint', style: 'margin-top:8px', text: p.trend }))];
  for (const c of p.charts) out.push(card(c.title, "Each point is the average over its time; lines mark Auto's changes", chart(c.points, p)));
  const list = p.changes.length
    ? p.changes.map(([tone, what, detail]) => h('div', { class: 'change' }, h('span', { class: `dot xs tone-${tone}` }), h('span', { text: what }), h('span', { class: 'hint', text: detail })))
    : [h('div', { class: 'muted', text: S.tuning === 'Auto' ? 'None yet: Auto starts testing a few minutes after the bot starts playing.' : 'None: Auto is off (turn it on in Basic settings).' })];
  out.push(card("Auto's changes", 'Newest first. Kept only when the gold per hour was clearly better.', ...list, h('div', { class: 'hint', style: 'margin-top:6px', text: K.auto_explain })));
  body.replaceChildren(...out);
}

const TONE = { good: '#0aac23', gold: '#f2b33d', muted: '#9aa1ad' };

/** A line chart of points ([t, value, tip]) over p.from..p.now, with Auto's change marks. */
function chart(points, p) {
  const NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(NS, 'svg');
  svg.classList.add('chart');
  const el = (tag, attrs, text) => {
    const e = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    if (text != null) e.textContent = text;
    svg.append(e);
    return e;
  };
  const draw = () => {
    svg.replaceChildren();
    const W = svg.clientWidth || 600;
    const H = 160;
    svg.setAttribute('viewBox', `0 0 ${W} ${H}`);
    const L = 48;
    const R = W - 12;
    const T = 10;
    const B = H - 22;
    const from = p.from;
    const to = Math.max(p.now, from + 1);
    const top = Math.max(1, ...points.map((q) => q[1])) * 1.15;
    const x = (t) => L + ((t - from) / (to - from)) * (R - L);
    const y = (v) => B - (v / top) * (B - T);
    for (let i = 0; i <= 2; i++) {
      const v = (top * i) / 2;
      el('line', { x1: L, x2: R, y1: y(v), y2: y(v), stroke: '#2b303a' });
      el('text', { x: L - 6, y: y(v) + 4, 'text-anchor': 'end' }, compact(v));
    }
    el('text', { x: L, y: H - 6 }, p.start_label);
    el('text', { x: R, y: H - 6, 'text-anchor': 'end' }, 'now');
    const tips = [];
    for (const [t, tone, text] of p.marks) {
      const xx = x(t);
      el('line', { x1: xx, x2: xx, y1: T, y2: B, stroke: TONE[tone], 'stroke-opacity': 0.7, 'stroke-width': 1.5 });
      el('circle', { cx: xx, cy: T, r: 3.5, fill: TONE[tone] });
      tips.push({ x: xx, y: null, text });
    }
    // Lines between points, broken where play stopped for a while.
    let gap = Infinity;
    for (let i = 1; i < points.length; i++) gap = Math.min(gap, points[i][0] - points[i - 1][0]);
    gap = (Number.isFinite(gap) ? gap : 1) * 3;
    let run = [];
    const flush = () => {
      if (run.length > 1) el('polyline', { points: run.map((q) => q.join(',')).join(' '), fill: 'none', stroke: '#f2b33d', 'stroke-width': 2, 'stroke-linejoin': 'round' });
      run = [];
    };
    let last = null;
    for (const [t, v, text] of points) {
      if (last != null && t - last > gap) flush();
      const pt = [x(t), y(v)];
      run.push(pt);
      el('circle', { cx: pt[0], cy: pt[1], r: 2.5, fill: '#f2b33d' });
      tips.push({ x: pt[0], y: pt[1], text });
      last = t;
    }
    flush();
    svg._tips = tips;
  };
  svg.addEventListener('mousemove', (e) => {
    const r = svg.getBoundingClientRect();
    const mx = e.clientX - r.left;
    const my = e.clientY - r.top;
    const hit = (svg._tips || []).find((q) => (q.y == null ? Math.abs(q.x - mx) < 5 : Math.hypot(q.x - mx, q.y - my) < 10));
    tip(hit && hit.text, e);
  });
  svg.addEventListener('mouseleave', () => tip(null));
  new ResizeObserver(draw).observe(svg);
  return svg;
}

function tip(text, e) {
  const t = $('tip');
  t.hidden = !text;
  if (!text) return;
  t.textContent = text;
  t.style.left = `${Math.min(e.clientX + 12, window.innerWidth - t.offsetWidth - 8)}px`;
  t.style.top = `${e.clientY + 14}px`;
}

// ---- top and bottom bars ----

function renderBars() {
  const st = snap.status;
  $('mini').hidden = tab === 'dashboard';
  setDot($('mini-dot'), st.tone, false);
  $('mini-dot').classList.add('sm');
  $('mini-title').textContent = st.title;

  const u = snap.update;
  renderIf($('update'), u, () => {
    const btn = (text, cmd, gold) => h('button', { class: gold ? 'btn gold sm' : 'btn sm', style: gold ? 'height:26px' : '', text, onclick: () => invoke(cmd) });
    switch (u.kind) {
      case 'idle':
        return btn('Check for updates', 'check_update');
      case 'checking':
        return [h('span', { class: 'spinner tone-muted' }), h('span', { class: 'muted', text: 'Checking for updates...' })];
      case 'uptodate':
        return [h('span', { style: 'color:var(--good)', text: '✔' }), h('span', { class: 'muted', text: 'Up to date' }), btn('Check again', 'check_update')];
      case 'available':
        return [
          h('b', { style: 'color:var(--gold)', text: `v${u.version} is out` }),
          h('a', { text: "What's new", onclick: openNotes }),
          u.download ? btn('Install update', 'install_update', true) : h('a', { text: 'Download', onclick: () => invoke('open_url', { url: u.page }) }),
        ];
      case 'installing':
        return [h('span', { class: 'spinner tone-muted' }), h('span', { text: `Installing v${u.version}...` })];
      case 'installed':
        return [h('span', { text: `v${u.version} is installed.` }), btn('Restart now', 'restart_app', true)];
      default:
        return [h('span', { class: 'muted', title: u.error, text: "Couldn't check for updates" }), h('a', { text: 'Releases', onclick: () => invoke('open_url', { url: K.releases_page }) }), btn('Retry', 'check_update')];
    }
  });
  if (u.kind !== 'available') $('notes').hidden = true;
  const err = $('save-error');
  err.hidden = !snap.save_error;
  err.textContent = snap.save_error || '';
}

/** "What's new": the available update's release notes, with Install and the release page. */
function openNotes() {
  const u = snap.update;
  $('notes-title').textContent = `What's new in v${u.version}`;
  const notes = u.notes.map(([kind, text]) => h('div', { class: kind === 'heading' ? 'heading' : kind === 'bullet' ? 'bullet' : 'muted' }, kind === 'bullet' ? h('span', { text }) : text));
  $('notes-body').replaceChildren(...(notes.length ? notes : [h('div', { class: 'muted', text: 'This release came without notes.' })]));
  $('notes-install').hidden = !u.download;
  $('notes').hidden = false;
}

function render() {
  if (!snap || !S) return;
  renderBars();
  if (tab === 'dashboard') renderDashboard();
}

// ---- start ----

async function poll() {
  for (;;) {
    try {
      take(await invoke('state'));
    } catch (e) {
      console.error(e);
    }
    await sleep(250);
  }
}

async function main() {
  K = await invoke('init');
  snap = await invoke('state');
  S = snap.settings;
  $('version').textContent = `v${K.version}`;
  for (const b of $('tabs').children) b.addEventListener('click', () => show(b.dataset.tab));
  $('mini').addEventListener('click', () => show('dashboard'));
  $('notes-close').addEventListener('click', () => ($('notes').hidden = true));
  $('notes').addEventListener('click', (e) => {
    if (e.target === $('notes')) $('notes').hidden = true;
  });
  $('notes-install').addEventListener('click', () => {
    $('notes').hidden = true;
    invoke('install_update');
  });
  $('notes-page').addEventListener('click', () => invoke('open_url', { url: snap.update.page }));
  const auto = $('auto-update');
  auto.addEventListener('change', () => set('auto_update', auto.checked));
  bind(() => (auto.checked = S.auto_update));
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') $('notes').hidden = true;
  });
  // No browser menu or reload in an app window.
  document.addEventListener('contextmenu', (e) => {
    if (!e.target.closest('.selectable, input')) e.preventDefault();
  });
  window.addEventListener('resize', drawLive);

  buildDashboard();
  buildBasic();
  buildAdvanced();
  buildStats();
  refresh();
  render();
  poll();
  liveLoop();
}

main();
