const day = { month: 'short', day: 'numeric' };
const time = { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
const precisions = { day, time, minute: { ...day, ...time } };
const year = (at) => (Math.abs(at - Date.now()) < 300 * 864e5 ? {} : { year: 'numeric' });

function refresh() {
  for (const label of document.querySelectorAll('time[data-at]')) {
    const at = new Date(Number(label.dataset.at));
    const today = at.toDateString() === new Date().toDateString();
    const precision = label.dataset.precision.replace('recent', today ? 'time' : 'day');
    label.textContent = at.toLocaleString('en-US', { ...precisions[precision], ...(precision === 'time' ? {} : year(at)) });
  }
  for (const title of document.querySelectorAll('.day')) title.remove();
  if (document.querySelector('.order')) return;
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
const asking = () => document.querySelector(':popover-open, dialog[open]') !== null;
const mac = navigator.platform.startsWith('Mac');
const editing = (target) => target.isContentEditable || target.closest('input:not([type=checkbox]), textarea, select');
const deleteKey = (event) => !event.repeat && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey &&
  !editing(event.target) && (event.key === 'Delete' || (mac && event.key === 'Backspace'));

for (const button of document.querySelectorAll('.trash')) {
  button.title += mac ? '  ⌫ / Del' : '  Del';
  button.setAttribute('aria-keyshortcuts', mac ? 'Backspace Delete' : 'Delete');
}

let run = null; // Cards from .from to .to in reading order; .was: the ticks before it.
let press = null; // The mouse button or finger that is down.
let swallow = false; // The click that ends this press is none.

function count() {
  const chosen = ticks().filter((tick) => tick.checked).length;
  document.querySelector('.selection .count').textContent = `${chosen} selected`;
  document.querySelector('#delete-title').textContent = chosen === 1
    ? 'Delete this file from Cloud?' : `Delete ${chosen} files from Cloud?`;
  document.querySelector('#delete-details').textContent = chosen === 1
    ? 'The file and its link are deleted permanently.' : 'The files and their links are deleted permanently.';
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
  const elsewhere = target.closest('[popover], dialog, .bar, .tools, .order, .more a');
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
  } else if (event.key === 'Escape' && !selecting() && !event.repeat && document.querySelector('.order')) {
    document.querySelector('.order a').click();
  } else if (!selecting()) {
    return;
  } else if (event.key === 'Escape' && !event.repeat) {
    leave();
  } else if (command && event.key === 'a') {
    document.querySelector('[data-all]').click();
  } else if (deleteKey(event)) {
    document.querySelector('.selection .trash').click();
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
function fit(video) {
  Object.assign(video.style, { maxWidth: `${video.videoWidth}px`, maxHeight: `${video.videoHeight}px` });
}
for (const video of document.querySelectorAll('.viewer video')) {
  if (video.readyState) fit(video); else video.addEventListener('loadedmetadata', () => fit(video));
}

// A file opens over the library: the address becomes its link, Back returns. Without this script the link opens its page.
const viewer = document.querySelector('dialog.viewer');
const title = document.title;
let viewed = null; // The picture of the library that is open.

function view(picture) {
  viewed = picture;
  const part = (name) => viewer.querySelector(name);
  const card = picture.parentElement;
  const file = picture.pathname.replace('/m/', '/f/');
  const name = picture.title;
  Object.assign(part('h1'), { textContent: name, title: name });
  part('.who').replaceChildren(card.querySelector('[popovertarget] time').parentElement.cloneNode(true));
  part('[data-copy]').dataset.copy = card.querySelector('[data-copy]').dataset.copy;
  part('[data-download]').href = `${file}?download`;
  part('#delete-viewed input').value = card.querySelector(':scope > input').value;
  stop();
  part('figure').append(...(picture.querySelector('.play') ? film(file, picture.querySelector('img')) : [still(file, name)]));
  document.title = title.replace('Library', () => name);
  if (viewer.open) return;
  const root = document.documentElement;
  root.style.setProperty('--scrollbar', `${innerWidth - root.clientWidth}px`);
  viewer.showModal();
}

function still(src, alt) {
  const image = Object.assign(new Image(), { src, alt });
  image.dataset.zoom = '';
  return image;
}

function film(file, poster) {
  const video = document.createElement('video');
  Object.assign(video, { controls: true, playsInline: true, preload: 'metadata', src: poster ? file : `${file}#t=0.001` });
  if (!poster) {
    video.addEventListener('loadedmetadata', () => fit(video));
    return [video];
  }
  video.poster = poster.src;
  // The browser asks the server again before it shows a poster; the picture of the card is there at once.
  const cover = Object.assign(new Image(), { src: poster.src, alt: '', className: 'cover' });
  video.addEventListener('loadedmetadata', () => { fit(video); cover.remove(); });
  return [cover, video];
}

function stop() {
  const video = viewer.querySelector('video');
  if (video) {
    video.removeAttribute('src');
    video.load();
  }
  viewer.querySelector('figure').replaceChildren();
}

document.addEventListener('click', (event) => {
  const link = event.target.closest('.picture, [data-back]');
  if (!link || event.defaultPrevented || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  if (link.matches('.picture')) {
    // Arrivals can move the library under the file: Back must not scroll it to the place of before.
    history.scrollRestoration = 'manual';
    history.pushState({ opened: true }, '', link.pathname);
    view(link);
  } else if (history.state?.opened) {
    if (viewer) unview();
    history.back();
  } else {
    return;
  }
  event.preventDefault();
});

function unview(neighbour) {
  if (!viewer.open) return;
  viewer.querySelector('[data-delete]').hidePopover();
  viewer.close();
  stop();
  document.title = title;
  const focus = viewed?.isConnected ? viewed : neighbour ?? document.querySelector('header nav [aria-current=page]');
  focus?.focus({ preventScroll: true });
}

viewer?.addEventListener('cancel', (event) => {
  event.preventDefault();
  viewer.querySelector('[data-back]').click();
});

addEventListener('popstate', () => {
  const picture = document.querySelector(`.picture[href="${location.pathname}"]`);
  if (viewer && picture) view(picture);
  else if (viewer && (location.pathname === '/library' || history.state?.opened)) {
    if (history.state?.opened) history.replaceState(null, '', library);
    unview();
    // WebKit scrolls after this event.
    setTimeout(() => { history.scrollRestoration = 'auto'; }, 100);
  }
  // After a reload of one of them both addresses belong to one document.
  else if (viewer || document.querySelector('main.viewer')) location.reload();
});

document.addEventListener('keydown', (event) => {
  const open = document.querySelector('main.viewer, dialog.viewer[open]');
  if (!open || document.querySelector(':popover-open') || editing(event.target) ||
      document.fullscreenElement || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
  if (deleteKey(event) && open.querySelector('.trash')) {
    event.preventDefault();
    open.querySelector('.trash').click();
  } else if (event.key === 'Escape' && open.querySelector('[data-back]')) {
    event.preventDefault();
    if (!event.repeat) open.querySelector('[data-back]').click();
  } else if (step && viewer && !event.target.matches('video') && !viewer.querySelector('.full')) {
    const all = [...document.querySelectorAll('.picture')];
    const next = all[all.indexOf(viewed) + step];
    if (!next) return;
    history.replaceState(history.state, '', next.pathname);
    view(next);
  }
});

let resting;
function showClose({ target }) {
  const open = target.closest?.('.viewer');
  if (!open) return;
  open.classList.add('moving');
  clearTimeout(resting);
  resting = setTimeout(() => open.classList.remove('moving'), 2000);
}

for (const type of ['pointermove', 'pointerdown']) {
  document.addEventListener(type, (event) => {
    if (event.pointerType === 'mouse' || (event.pointerType === 'pen' && !event.buttons)) showClose(event);
  });
}
// A tap can hit a link revealed under it on pointerdown.
document.addEventListener('click', (event) => { if (event.detail) showClose(event); });

// The same form post and page as without this script, but the scroll position stays.
document.addEventListener('submit', async (event) => {
  const form = event.target;
  if (!form.matches('[data-live]')) return;
  event.preventDefault();
  const button = event.submitter;
  if (!button || button.disabled) return;
  const body = new URLSearchParams(new FormData(form, button));
  button.disabled = true;
  try {
    const response = await fetch(form.action, { method: 'POST', body });
    if (!response.ok || new URL(response.url).pathname !== '/library') throw new Error();
    if (!viewer) return location.replace(response.url);
    const page = await response.text();
    form.hidePopover();
    take(page, true);
  } catch {
    alert('Something went wrong. Reload the page and try again.');
  } finally {
    button.disabled = false;
  }
});

let held = null; // The card that keeps its place on the screen, and the scroll position at which it does.

// The person a version is of. Another tab can have signed in as somebody else.
const person = (version) => version.split('-')[0];

// Puts the library as the server has it now into the page. Cards that stay are not touched: no picture loads again.
function take(text, own) {
  const fresh = new DOMParser().parseFromString(text, 'text/html').querySelector('main');
  const main = document.querySelector('main');
  if (person(fresh.dataset.version) !== person(main.dataset.version)) return location.reload();
  const revision = (page) => Number(page.dataset.version.split('-').at(-1));
  if (own && revision(fresh) < revision(main)) return;
  const grid = main.querySelector('.grid');
  const key = (card) => card.querySelector('.picture').getAttribute('href');
  const ends = (card) => card.querySelector('[popovertarget] time').dataset.at;
  const rank = (card) => card.dataset.rank.split('-').map(Number);
  const below = (card, other) => {
    const [mine, its] = [card, other].map(rank);
    const first = mine.findIndex((number, index) => number !== its[index]);
    return first < 0 || mine[first] < its[first];
  };
  const top = (card) => card.querySelector('.picture').getBoundingClientRect().top;

  const old = new Map([...grid.children].map((card) => [key(card), card]));
  const cards = [...fresh.querySelectorAll('.card')];
  const keys = new Set(cards.map(key));
  // Arrivals push the last cards to the next page. Here they stay, perhaps ticked or open.
  const last = !own && fresh.querySelector('.more') && cards.at(-1);
  let pushed = false;
  const gone = [];
  for (const [name, card] of old) {
    if (keys.has(name)) continue;
    if (last && below(card, last)) pushed = true;
    else gone.push(card);
  }

  const stays = (card) => card.isConnected && !gone.includes(card);
  let neighbour;
  if (viewer.open && gone.includes(viewed.parentElement)) {
    const before = [...old.values()];
    const index = before.indexOf(viewed.parentElement);
    neighbour = before.slice(index + 1).find(stays) ?? before.slice(0, index).reverse().find(stays);
  }
  // The same card until the person scrolls: in a grid the first visible one changes with each arrival.
  if (!scrollY) held = null;
  else if (held?.at !== scrollY || !stays(held.card)) {
    const card = [...old.values()].find((one) => stays(one) && one.getBoundingClientRect().bottom > 0);
    held = card ? { card } : null;
  }
  const before = held && top(held.card);

  for (const card of gone) card.remove();
  let at = grid.firstElementChild;
  for (const card of cards) {
    const mine = old.get(key(card));
    if (!mine) {
      // A page further down takes only what moves up from below.
      if (at && library.includes('before=')) continue;
      card.classList.add('new');
      grid.insertBefore(card, at);
      continue;
    }
    at = mine.nextElementSibling;
    if (ends(mine) === ends(card)) continue;
    for (const part of ['.caption', '[popover]']) mine.querySelector(part).replaceWith(card.querySelector(part));
  }

  const swap = (name, put) => {
    const [was, now] = [main, fresh].map((from) => from.querySelector(name));
    if (was && now && was.isEqualNode(now)) return;
    was?.remove();
    if (now) put(now);
  };
  swap('.space', (part) => main.querySelector('.tools').prepend(part));
  swap('.filter', (part) => main.querySelector('.tools').append(part));
  swap('.empty', (part) => grid.before(part));
  swap('.order', (part) => grid.before(part));
  if (!pushed) {
    swap('.more', (part) => grid.after(part));
    main.querySelector('[data-all]').textContent = fresh.querySelector('[data-all]').textContent;
  }
  main.dataset.version = fresh.dataset.version;

  if (run) {
    const all = ticks();
    const [from, to] = [run.from, run.to].map((index) => all.indexOf(run.all[index]));
    const was = all.map((tick) => run.was[run.all.indexOf(tick)] ?? false);
    run = from < 0 || to < 0 ? null : { ...run, all, was, from, to };
  }
  refresh();
  count();
  if (held) {
    scrollBy(0, top(held.card) - before);
    held.at = scrollY;
  }
  if (viewer.open && !viewed.isConnected) {
    // The viewer's entry can be reached again with Forward.
    history.replaceState(null, '', library);
    unview(neighbour?.querySelector('.picture') ?? grid.querySelector('.picture'));
    history.back();
  }
}

// While the page is visible it waits for changes of the library: uploads, deletions, ended links.
const library = location.href;
const pause = (time) => new Promise((done) => { setTimeout(done, time); });
const busy = () => press !== null || document.querySelector(':popover-open') !== null;
let listening = null;

function listen() {
  listening?.abort();
  if (!viewer || document.hidden) return;
  listening = new AbortController();
  hear(listening.signal);
}

async function hear(signal) {
  const version = () => document.querySelector('main').dataset.version;
  // Longer than the server holds an answer: a dead connection says nothing.
  const ask = (address) => fetch(address, { redirect: 'manual', signal: AbortSignal.any([signal, AbortSignal.timeout(40000)]) });
  while (!signal.aborted) {
    try {
      let answer = await ask(`/library/changes?seen=${version()}`);
      const news = answer.status === 200 ? await answer.text() : version();
      if (person(news) !== person(version())) return location.reload();
      if (news !== version()) {
        while (busy()) await pause(200);
        const seen = version();
        answer = await ask(library);
        const page = await answer.text();
        if (answer.ok && !signal.aborted && !busy() && version() === seen) take(page);
      }
      // Signed out: the answer leads to the sign-in.
      if (answer.type === 'opaqueredirect') return;
      if (!answer.ok) throw new Error();
    } catch {
      if (!signal.aborted) await pause(5000);
    }
  }
}

document.addEventListener('visibilitychange', listen);

refresh();
listen();
