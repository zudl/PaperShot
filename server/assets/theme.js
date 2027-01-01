// Loaded before the style sheet, not deferred: the first paint is in the right theme already.
{
  const themes = ['light', 'dark'];
  let theme = matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';

  // Where the browser refuses storage, the choice lasts as long as the page.
  const read = () => { try { return localStorage.getItem('theme'); } catch { return null; } };
  const store = () => { try { localStorage.setItem('theme', theme); } catch { /* see above */ } };

  const apply = () => {
    const stored = read();
    if (themes.includes(stored)) theme = stored; else store();
    document.documentElement.style.colorScheme = theme;
    document.querySelector('meta[name=color-scheme]').content = theme;
  };

  apply();
  // Chosen in another tab, or on a page after this one that Back leaves.
  addEventListener('storage', apply);
  addEventListener('pageshow', apply);

  document.addEventListener('click', (event) => {
    if (!event.target.closest('[data-theme]')) return;
    theme = theme === 'dark' ? 'light' : 'dark';
    store();
    apply();
  });
}
