  document.documentElement.classList.remove('no-js');
  const root = document.documentElement, mq = matchMedia('(prefers-color-scheme: dark)');
  const isDark = () => root.dataset.theme ? root.dataset.theme === 'dark' : mq.matches;
  const meta = document.querySelector('meta[name=theme-color]');
  const paint = () => { if (meta) meta.content = isDark() ? '#0e0d0b' : '#f5f1ea'; };
  try { const t = localStorage.getItem('theme'); if (t === 'dark' || t === 'light') root.dataset.theme = t; } catch {}
  paint(); mq.addEventListener('change', paint);
  document.getElementById('theme').addEventListener('click', () => {
    const t = isDark() ? 'light' : 'dark'; root.dataset.theme = t; paint();
    try { localStorage.setItem('theme', t); } catch {}
  });
  const hd = document.getElementById('top');
  const bar = () => hd.classList.toggle('on', scrollY > 12);
  addEventListener('scroll', bar, { passive: true }); bar();
  const io = new IntersectionObserver(es => es.forEach(e => { if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); } }), { threshold: .12, rootMargin: '0px 0px -40px' });
  document.querySelectorAll('.rv').forEach(el => io.observe(el));
  document.querySelectorAll('.tile').forEach(t => t.addEventListener('pointermove', e => { const r = t.getBoundingClientRect(); t.style.setProperty('--x', e.clientX - r.left + 'px'); t.style.setProperty('--y', e.clientY - r.top + 'px'); }));
