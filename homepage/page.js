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
    $('agent').textContent = tab.textContent;
    document.querySelector('.timeline').scrollTop = 0;
    for (const item of tabs) {
      item.setAttribute('aria-pressed', item === tab);
      document.getElementById(item.getAttribute('aria-controls')).hidden = item !== tab;
    }
  };
}

const $ = id => document.getElementById(id);
const ctx = document.querySelector('canvas').getContext('2d');
const trails = [['Ember Ridge','8.4 km · 620 m ascent'],['Alpine Lake','5.1 km · 240 m ascent'],['Pine Pass','11 km · 950 m ascent']];
let trail = 0, night = false;
function landscape() {
  const colors = night ? ['#11132f','#675587','#a9ceff'] : [
    ['#995073','#ffac64','#ffedac'],['#427fa0','#9de0e6','#fff9cc'],['#496258','#ebc585','#fff5cc']
  ][trail];
  const sky = ctx.createLinearGradient(0,0,0,128);
  sky.addColorStop(0,colors[0]); sky.addColorStop(1,colors[1]);
  ctx.fillStyle = sky; ctx.fillRect(0,0,400,200);
  ctx.fillStyle = colors[2];
  for (let y=-30;y<=30;y++) {
    const w = Math.round(Math.sqrt(900-y*y));
    ctx.fillRect(286-w,70+y,w*2,1);
  }
  if (night) for(let i=0;i<140;i++) ctx.fillRect(i*137%400,i*i*37%90,1,1);
  for(let layer=0;layer<5;layer++) {
    ctx.fillStyle = night ? ['#585486','#39385e','#242148','#171735','#0c0e21'][layer] : ['#b96063','#864364','#582f51','#321f3d','#18142a'][layer];
    for(let x=0;x<400;x++) {
      const t=x+layer*111+trail*86;
      const y=Math.round(91+layer*25+24*Math.sin(t/33)+7*Math.cos(t/9)+2*Math.sin(t/2)-Math.abs(x-220)*.12);
      ctx.fillRect(x,y,1,200);
      if(layer>=2 && x%5===0) {
        const h=Math.floor((layer-1)*(6+5*Math.sin(t*31)));
        for(let j=0;j<h;j++) {
          const w=Math.floor(j/6);
          ctx.fillRect(x-w,y-h+j,2*w+1,1);
        }
      }
    }
  }
  $('number').textContent = `Trail 0${trail+1} / 03`;
  [$('name').textContent,$('stats').textContent] = trails[trail];
  $('url').textContent = `localhost:5173/${trail+1}`;
  $('night').textContent = night ? '☀' : '☾';
}
landscape();
$('next').onclick = $('explore').onclick = () => { trail=(trail+1)%3; landscape(); };
$('back').onclick = () => { trail=(trail+2)%3; landscape(); };
$('reload').onclick = () => { trail=0; landscape(); };
$('night').onclick = () => { night=!night; landscape(); };
$('expand').onclick = () => {
  const expanded = $('workspace').classList.toggle('expanded');
  $('expand').setAttribute('aria-label', expanded ? 'Collapse demo' : 'Expand demo');
};
document.addEventListener('keydown', e => {
  if(e.key==='Escape' && $('workspace').classList.contains('expanded')) $('expand').click();
});
for (const row of document.querySelectorAll('[data-agent]')) row.onclick=()=>tabs[row.dataset.agent].click();
$('preview').onclick=()=>{ $('reload').click(); $('explore').focus(); };

const commands = new Map([
  ['help','Demo commands: ls, pwd, npm test, npm run dev, git status, clear'],
  ['ls','src  public  package.json  README.md'], ['pwd','~/trailhead'],
  ['git status','On branch main · working tree clean'],
  ['npm run dev','Ready in 204 ms · http://localhost:5173'],
  ['npm test','✓ routes (8 tests)\n✓ navigation (4 tests)\n12 passed · 318 ms']
]);
function run(command) {
  const log=$('log');
  if(command==='clear') { log.replaceChildren(); return; }
  const line=document.createElement('span');
  line.textContent=`❯ ${command}\n`;
  log.append(line,(commands.get(command) || 'Simulated terminal. Type help for commands.')+'\n');
  log.parentElement.scrollTop=log.parentElement.scrollHeight;
}
$('run').onclick=()=>run('npm test');
$('run').click();
$('command').onsubmit=e=>{ e.preventDefault(); run($('cmd').value.trim()); $('cmd').value=''; };
$('ask').onsubmit=e=>{
  e.preventDefault();
  const input=e.target.querySelector('input');
  const text=input.value.trim();
  if(!text) return;
  let answer='This is a scripted demo. Try “make it night”, “day”, “next trail” or “run tests”.';
  if (/night|dark|day|light/i.test(text)) {
    night=/night|dark/i.test(text); landscape();
    answer=`Updated the preview to ${night?'night':'day'} mode.`;
  } else if (/test/i.test(text)) {
    $('run').click(); answer='12 tests passed. See the terminal for details.';
  } else if (/next/i.test(text)) {
    $('next').click(); answer=`Showing ${trails[trail][0]} in the browser.`;
  }
  const prompt=document.createElement('div');
  prompt.className='prompt'; prompt.textContent=text;
  const current=document.querySelector('.timeline > div:not([hidden])');
  current.append(prompt,answer);
  current.parentElement.scrollTop=current.parentElement.scrollHeight;
  input.value='';
};
