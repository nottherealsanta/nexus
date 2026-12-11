const menu = document.querySelector('#menu');
const links = document.querySelector('nav');
function toggleMenu(open) {
  links.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', open);
  menu.textContent = open ? '×' : '☰';
}
menu.onclick = () => toggleMenu(!links.classList.contains('open'));
links.onclick = () => toggleMenu(false);
document.addEventListener('keydown', e => {
  if (e.key === 'Escape' && links.classList.contains('open')) {
    toggleMenu(false);
    menu.focus();
  }
});

for (const button of document.querySelectorAll('.command button')) {
  button.onclick = async () => {
    const code = button.previousElementSibling;
    try {
      await navigator.clipboard.writeText(code.innerText);
      button.textContent = 'Copied!';
    } catch {
      window.getSelection().selectAllChildren(code);
      button.textContent = 'Selected';
    }
    setTimeout(() => button.textContent = 'Copy', 2000);
  };
}

const theme = document.querySelector('#theme');
const root = document.documentElement;
const sun = theme.innerHTML;
function syncTheme() {
  const light = root.dataset.theme === 'light';
  theme.setAttribute('aria-label', light ? 'Switch to dark mode' : 'Switch to light mode');
  theme.innerHTML = light ? '<svg viewBox="0 0 24 24"><path d="M21 14A9 9 0 0 1 10 3a9 9 0 1 0 11 11Z"/></svg>' : sun;
}
theme.onclick = () => {
  root.dataset.theme = root.dataset.theme === 'light' ? 'dark' : 'light';
  syncTheme();
  try { localStorage.nexusTheme = root.dataset.theme; } catch {}
};
syncTheme();

const tabs = document.querySelectorAll('.tabs button');
for (const tab of tabs) {
  tab.onclick = () => {
    for (const item of tabs) {
      item.setAttribute('aria-pressed', item === tab);
      document.getElementById(item.getAttribute('aria-controls')).hidden = item !== tab;
    }
  };
}

const canvas = document.querySelector('canvas');
canvas.width = 1800;
canvas.height = 1200;
const ctx = canvas.getContext('2d');
ctx.fillStyle = '#e8a46e';
for (let i = 0; i < 44; i++) {
  const t = i / 44;
  ctx.globalAlpha = .75 * Math.sin(Math.PI*t);
  for (let x = 0; x < 1800; x += 10) {
    const y = 600 + (370 + t*190)*Math.sin(x/270 - 1.2 + t*1.35) + 45*Math.cos(x/100);
    ctx.fillRect(x,y,3,3);
  }
}
