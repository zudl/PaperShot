const day = { month: 'short', day: 'numeric' };
const time = { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
const precisions = { day, time, minute: { ...day, ...time } };
const year = (at) => (Math.abs(at - Date.now()) < 300 * 864e5 ? {} : { year: 'numeric' });

function refresh() {
  for (const label of document.querySelectorAll('time[data-at]')) {
    const at = new Date(Number(label.dataset.at));
    const { precision } = label.dataset;
    label.textContent = at.toLocaleString('en-US', { ...precisions[precision], ...(precision === 'time' ? {} : year(at)) });
  }
  // Only the browser knows where the days of its zone begin.
  let last = null;
  for (const card of document.querySelectorAll('.card')) {
    const at = new Date(Number(card.querySelector('time').dataset.at));
    if (at.toDateString() !== last) card.prepend(heading(at));
    last = at.toDateString();
  }
}

function heading(at) {
  const yesterday = new Date();
  yesterday.setDate(yesterday.getDate() - 1);
  const title = document.createElement('h2');
  title.className = 'day';
  title.textContent = at.toDateString() === new Date().toDateString() ? 'Today'
    : at.toDateString() === yesterday.toDateString() ? 'Yesterday'
      : at.toLocaleDateString('en-US', { weekday: 'long', month: 'long', day: 'numeric', ...year(at) });
  return title;
}

// Selecting in the library: the mode is "something is ticked".
const ticks = () => [...document.querySelectorAll('.card > input')];
const selecting = () => document.querySelector('.card > input:checked') !== null;
const asking = () => document.querySelector(':popover-open') !== null;

let run = null; // Cards from .from to .to in reading order; .was: the ticks before it.
let press = null; // The mouse button or finger that is down.
let swallow = false; // The click that ends this press is none.

function count() {
  const chosen = ticks().filter((tick) => tick.checked).length;
  for (const label of document.querySelectorAll('[data-count]')) label.textContent = chosen;
  document.querySelector('.selection').hidden = !chosen;
}

function begin(from, on) {
  const all = ticks();
  run = { all, was: all.map((tick) => tick.checked), from, on };
  extend(from);
}

function extend(to) {
  run.to = to;
  const [first, last] = [Math.min(run.from, to), Math.max(run.from, to)];
  run.all.forEach((tick, at) => { tick.checked = at >= first && at <= last ? run.on : run.was[at]; });
  run.all[to].focus({ preventScroll: true });
  count();
}

function leave() {
  release();
  run = null;
  for (const tick of ticks()) tick.checked = false;
  count();
}

function nearest(x, y) {
  let [best, least] = [0, Infinity];
  ticks().forEach((tick, at) => {
    const card = tick.parentElement.getBoundingClientRect();
    // The heading of a day belongs to its row, not to its first card.
    const { top } = tick.previousElementSibling.getBoundingClientRect();
    // The row decides before the column.
    const away = Math.round(Math.max(top - y, y - card.bottom, 0)) * 1e5 + Math.max(card.left - x, x - card.right, 0);
    if (away < least) [best, least] = [at, away];
  });
  return { at: best, inside: least === 0 };
}

// Rows differ in length: a day begins a new one.
function beside(at, step) {
  const boxes = ticks().map((tick) => tick.getBoundingClientRect());
  let [best, least] = [at, Infinity];
  boxes.forEach((box, other) => {
    // Cards of one row differ by a part of a pixel.
    const rows = Math.round(box.top - boxes[at].top) * step;
    const away = rows * 1e5 + Math.abs(box.left - boxes[at].left);
    if (rows > 0 && away < least) [best, least] = [other, away];
  });
  return best;
}

function release() {
  clearTimeout(press?.hold);
  press = null;
}

function drag() {
  press.dragging = swallow = true;
  begin(press.from, !ticks()[press.from].checked);
  requestAnimationFrame(follow);
}

function reach() {
  const { at } = nearest(press.x, Math.max(0, Math.min(press.y, innerHeight)));
  if (at !== run.to) extend(at);
}

function follow(now) {
  if (!press?.dragging) return;
  const edge = 80;
  const past = Math.max(Math.min(press.y - edge, 0), -2 * edge) || Math.min(Math.max(press.y - innerHeight + edge, 0), 2 * edge);
  scrollBy(0, past * (now - (press.time ?? now)) / 60);
  press.time = now;
  reach();
  requestAnimationFrame(follow);
}

document.addEventListener('pointerdown', (event) => {
  release();
  if (!selecting()) run = null;
  const { target, clientX: x, clientY: y } = event;
  const elsewhere = target.closest('[popover], .bar, .more a');
  swallow = asking() && !elsewhere;
  const touch = event.pointerType === 'touch';
  const scrollbar = x >= document.documentElement.clientWidth;
  if (swallow || elsewhere || scrollbar || !event.isPrimary || event.button || !ticks().length) return;
  if (touch && !target.closest('.card')) return;
  press = { id: event.pointerId, touch, x, y, startX: x, startY: y, from: nearest(x, y).at };
  if (touch) press.hold = setTimeout(drag, 400);
});

document.addEventListener('pointermove', (event) => {
  if (event.pointerId !== press?.id) return;
  if (!event.buttons) return release();
  Object.assign(press, { x: event.clientX, y: event.clientY });
  if (press.dragging) return reach();
  const moved = Math.hypot(press.x - press.startX, press.y - press.startY);
  if (press.touch) {
    if (moved > 10) release();
  } else if (moved > 5 && nearest(press.x, press.y).inside) {
    drag();
    reach();
  }
});

for (const type of ['pointerup', 'pointercancel']) {
  document.addEventListener(type, (event) => { if (event.pointerId === press?.id) release(); });
}

// Not passive: a held finger selects instead of scrolling.
document.addEventListener('touchmove', (event) => { if (press?.dragging) event.preventDefault(); }, { passive: false });

for (const type of ['dragstart', 'selectstart']) {
  document.addEventListener(type, (event) => { if (press) event.preventDefault(); });
}

document.addEventListener('contextmenu', (event) => {
  if (press?.dragging) event.preventDefault(); else release();
});

document.addEventListener('click', (event) => {
  const card = event.target.closest('.card');
  if (!card || event.target.closest('[popover]')) return;
  const tick = card.querySelector(':scope > input');
  const itself = event.target === tick;
  // The keyboard clicks without a press: detail 0.
  const none = swallow && event.detail > 0;
  if (!none && !itself && !selecting()) return;
  if (none || !itself) {
    event.preventDefault();
    event.stopPropagation();
  }
  if (none) return;
  const at = ticks().indexOf(tick);
  if (event.shiftKey && run) return extend(at);
  // The browser has turned the tick already.
  if (itself) tick.checked = !tick.checked;
  begin(at, !tick.checked);
}, { capture: true });

document.addEventListener('click', (event) => {
  if (!event.target.closest('[data-all]')) return;
  run = null;
  for (const tick of ticks()) tick.checked = true;
  count();
});

document.addEventListener('reset', leave);

document.addEventListener('keydown', (event) => {
  if (asking()) return;
  if (!selecting() && !press) run = null;
  const all = ticks();
  const at = all.indexOf(event.target);
  const command = event.metaKey || event.ctrlKey;
  const step = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -1, ArrowDown: 1 }[event.key];
  if (at >= 0 && step && !command && !event.altKey) {
    const upright = event.key === 'ArrowUp' || event.key === 'ArrowDown';
    const to = upright ? beside(at, step) : Math.max(0, Math.min(at + step, all.length - 1));
    if (event.shiftKey) {
      if (run?.to !== at) begin(at, true);
      extend(to);
    }
    all[to].focus();
  } else if (at >= 0 && run && event.shiftKey && event.key === ' ') {
    // Firefox does not tell the click of Space about Shift.
    extend(at);
  } else if (!selecting()) {
    return;
  } else if (event.key === 'Escape') {
    leave();
  } else if (command && event.key === 'a') {
    document.querySelector('[data-all]').click();
  } else if (event.key === 'Delete' || event.key === 'Backspace') {
    document.querySelector('.selection [popovertarget]').click();
  } else {
    return;
  }
  event.preventDefault();
});

document.addEventListener('click', async (event) => {
  const button = event.target.closest('[data-copy]');
  if (!button) return;
  const label = button.dataset.label ??= button.textContent;
  try {
    await navigator.clipboard.writeText(button.dataset.copy);
    button.textContent = 'Copied';
  } catch {
    button.textContent = 'Copy failed';
  }
  setTimeout(() => { button.textContent = label; }, 1500);
});

document.addEventListener('click', (event) => {
  if (event.target.matches('[data-zoom]')) event.target.classList.toggle('full');
});

// A number typed beside another choice would be lost.
document.addEventListener('input', ({ target }) => {
  if (target.matches('.limit [name=gb]')) target.form.querySelector('[value=own]').checked = true;
});

// The page fills with a video, but not beyond its own pixels.
for (const video of document.querySelectorAll('.viewer video')) {
  const fit = () => Object.assign(video.style, { maxWidth: `${video.videoWidth}px`, maxHeight: `${video.videoHeight}px` });
  if (video.readyState) fit(); else video.addEventListener('loadedmetadata', fit);
}

// The same form post and page as without this script, but the scroll position stays.
document.addEventListener('submit', async (event) => {
  const form = event.target;
  if (!form.matches('[data-live]')) return;
  event.preventDefault();
  const button = event.submitter;
  const body = new URLSearchParams(new FormData(form, button));
  button.disabled = true;
  try {
    const response = await fetch(button.getAttribute('formaction') ?? form.action, { method: 'POST', body });
    if (!response.ok || new URL(response.url).pathname !== location.pathname) throw new Error();
    const page = new DOMParser().parseFromString(await response.text(), 'text/html');
    document.querySelector('main').replaceWith(page.querySelector('main'));
    run = null;
    refresh();
  } catch {
    alert('Something went wrong. Reload the page and try again.');
    button.disabled = false;
  }
});

refresh();
