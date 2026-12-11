(() => {
  const $ = id => document.getElementById(id);
  const root = $('workspace');
  const all = selector => [...root.querySelectorAll(selector)];
  const iconPaths = {
    panel:'M3 4H21V20H3ZM10 4V20', branch:'M6 3V15M18 9Q18 14 9 17M6 15a3 3 0 1 0 .1 0M18 3a3 3 0 1 0 .1 0',
    play:'M6 4L19 12L6 20Z', expand:'M4 10V4H10M14 4H20V10M20 14V20H14M10 20H4V14',
    maximize:'M14 4H20V10M4 14V20H10M20 4L4 20', close:'M5 5L19 19M5 19L19 5',
    chat:'M3 4H21V17H9L4 21Z', diff:'M3 4H21V20H3ZM12 4V20M5 12H10M14 12H19M16.5 9.5V14.5',
    send:'M5 11L12 4L19 11M12 4V20', back:'M11 5L4 12L11 19M4 12H20', forward:'M13 5L20 12L13 19M20 12H4',
    refresh:'M20 10A8 8 0 1 0 19 16M20 4V10H14', phone:'M6 2H18V22H6ZM11 19H13',
    mountain:'M2 19L10 4L18 19ZM14 11L16 8L22 19H18M7 10L10 12L13 10',
    terminal:'M4 6L10 12L4 18M13 18H21', trash:'M3 6H21M9 3H15M6 6L7 21H17L18 6M10 10V17M14 10V17',
    moon:'M20 15A9 9 0 0 1 9 4A9 9 0 1 0 20 15Z', sun:'M12 8a4 4 0 1 0 .01 0M12 2V4M12 20V22M2 12H4M20 12H22M5 5L6 6M18 18L19 19M5 19L6 18M18 6L19 5',
    file:'M5 3H14L19 8V21H5ZM14 3V8H19M8 13H16M8 17H13', chevron:'M9 6L15 12L9 18'
  };
  const icon = key => `<svg aria-hidden="true" viewBox="0 0 24 24"><path d="${iconPaths[key]}"/></svg>`;
  for (const el of all('[data-icon]')) el.innerHTML = icon(el.dataset.icon);
  function node(tag, text, cls='') {
    const el = document.createElement(tag);
    el.className = cls;
    el.textContent = text;
    return el;
  }
  const compact = matchMedia('(max-width:1040px)');
  function sidebar(on) {
    root.classList.toggle('fold', !on);
    $('sidebar').setAttribute('aria-expanded', on);
  }
  compact.onchange = () => sidebar(!compact.matches);
  $('sidebar').onclick = () => sidebar(root.classList.contains('fold'));
  sidebar(!compact.matches);
  $('expand').onclick = () => {
    const full = root.classList.toggle('expanded');
    $('expand').title = full ? 'Collapse demo' : 'Expand demo';
    $('expand').innerHTML = icon(full ? 'close' : 'expand');
    if (!full) root.scrollIntoView({block:'nearest'});
  };
  let zoom = '';
  function maximize(target) {
    zoom = target;
    for (const b of all('[data-zoom]')) {
      const pane = b.dataset.zoom;
      root.querySelector('.'+pane).hidden = !!target && pane !== target;
      b.title = target ? 'Restore split' : 'Maximize '+pane;
      b.innerHTML = icon(target ? 'close' : 'maximize');
    }
  }
  for (const b of all('[data-zoom]')) b.onclick = () => maximize(zoom ? '' : b.dataset.zoom);
  document.addEventListener('keydown', e => {
    if (e.key !== 'Escape' || $('review').open) return;
    if (zoom) maximize('');
    else if (root.classList.contains('expanded')) $('expand').click();
  });

  const trails = [['Ember Ridge','8.4 km','620 m'],['Alpine Lake','5.1 km','240 m'],['Pine Pass','11 km','950 m']];
  let trail, night, startNight, miles, pages, position;
  function render() {
    const [name,distance,ascent] = trails[trail];
    $('number').textContent = `Trail 0${trail+1} / 03`;
    $('name').textContent = name;
    $('stats').textContent = miles ? `${(parseFloat(distance)*.62137).toFixed(1)} mi · ${Math.round(parseInt(ascent)*3.281)} ft ascent` : `${distance} · ${ascent} ascent`;
    $('url').textContent = 'localhost:5173/'+name.toLowerCase().replace(' ','-');
    $('night').innerHTML = icon(night ? 'sun' : 'moon');
    $('back').disabled = !position;
    $('forward').disabled = position === pages.length-1;
    drawTrail(root.querySelector('canvas'),trail,night);
  }
  function navigate(delta) {
    trail = (trail+delta+trails.length)%trails.length;
    pages.splice(++position,Infinity,trail);
    render();
  }
  function phone(enabled) {
    root.classList.toggle('phone',enabled);
    $('phone').setAttribute('aria-pressed',enabled);
  }
  $('prev').onclick = () => navigate(-1);
  $('next').onclick = () => navigate(1);
  $('back').onclick = () => { trail=pages[--position]; render(); };
  $('forward').onclick = () => { trail=pages[++position]; render(); };
  $('reload').onclick = () => { night=startNight; render(); suggestions(); };
  $('night').onclick = () => { night=!night; render(); suggestions(); };
  $('phone').onclick = () => { phone(!root.classList.contains('phone')); suggestions(); };

  const files = new Map();
  function editFile(file,oldText,text) {
    files.set(file,[oldText,text]);
    $('changes').replaceChildren();
    for (const name of files.keys()) {
      const b = node('button','');
      b.innerHTML = icon('file');
      b.append(name,node('em',files.get(name)[0]?'M':'A'));
      b.onclick = () => review(name);
      $('changes').append(b);
    }
    $('files').disabled = !files.size;
  }
  function diff(name) {
    const [before,after] = files.get(name);
    return (before ? `- ${before}\n` : '')+after.split('\n').map(line=>'+ '+line).join('\n');
  }
  function review(name) {
    $('diffs').replaceChildren();
    for (const file of name ? [name] : files.keys()) {
      const pre = node('pre','');
      for (const line of diff(file).split('\n')) pre.append(node('span',line+'\n',line.startsWith('-')?'minus':''));
      $('diffs').append(node('strong','src/'+file),pre);
    }
    $('review').showModal();
  }
  $('files').onclick = () => review();
  $('close').onclick = () => $('review').close();

  const log = $('log');
  let history = [], cursor = 0;
  function output(text, cls='') {
    log.append(node('span',text+'\n',cls));
    log.parentElement.scrollTop = log.parentElement.scrollHeight;
  }
  function echo(cmd) {
    log.append(node('span','❯ ','path'));
    output(cmd);
  }
  function testOutput() {
    output(' ✓ src/routes.test.ts (8)    38ms\n ✓ src/Trail.test.tsx (4)    72ms','success');
    output(' Tests  12 passed (12)  ·  318ms','success');
  }
  function shell(cmd) {
    if (!cmd) return;
    history.push(cmd); cursor=history.length;
    echo(cmd);
    const file = cmd.replace(/^cat (\.\/)?(src\/)?/,'');
    switch (cmd) {
      case 'clear': log.replaceChildren(); break;
      case 'npm test': testOutput(); break;
      case 'npm run dev': output('VITE  ready in 204 ms\n ➜  Local: http://localhost:5173/','success'); break;
      case 'ls': output('src  public  package.json  README.md'); break;
      case 'ls src/': case 'ls src': output([...files.keys()].join('  ')); break;
      case 'pwd': output('/workspace/trailhead'); break;
      case 'git status': output('On branch main\n'+[...files].map(([key,[old]])=>(old?' M ':' A ')+'src/'+key).join('\n')); break;
      case 'git diff': for(const key of files.keys()) output('src/'+key+'\n'+diff(key)); break;
      case 'help': output('ls · ls src · cat src/Trail.tsx · pwd · git status · git diff · npm test · npm run dev · clear'); break;
      default: output(cmd.startsWith('cat ') && files.has(file) ? files.get(file)[1] : 'Demo shell: type help for supported commands.');
    }
  }
  $('command').onsubmit = e => { e.preventDefault(); shell($('cmd').value.trim()); $('cmd').value=''; };
  $('cmd').onkeydown = e => {
    if (!['ArrowUp','ArrowDown'].includes(e.key)) return;
    e.preventDefault();
    cursor=Math.max(0,Math.min(history.length,cursor+(e.key==='ArrowUp'?-1:1)));
    $('cmd').value=history[cursor] || '';
  };
  log.parentElement.onclick = () => { if (!getSelection().toString()) $('cmd').focus(); };
  $('clear').onclick = () => log.replaceChildren();

  const sessions = [
    ['Trail guide','Orchestrate','Build a hiking guide with pixel art. Check it on mobile and run the tests.'],
    ['Build pages','Build','Build the trail pages with distances and elevation.'],
    ['Mobile QA','Scout','Check all three routes on a phone.']
  ];
  const timeline = $('timeline');
  let current, turns, active, generation = 0;
  function append(index, ...items) {
    turns[index].push(...items);
    if (current === index) {
      timeline.append(...items);
      timeline.scrollTop=timeline.scrollHeight;
    }
  }
  function task(agent, description, result, action) {
    const b = node('button','','task');
    b.innerHTML=icon('chevron');
    b.append(node('strong',agent),description,node('em',result));
    b.onclick=action;
    return b;
  }
  function select(index) {
    current=index;
    if (compact.matches) sidebar(false);
    all('[data-session]').forEach((b,i)=>b.setAttribute('aria-pressed',index===i));
    [$('title').textContent,$('agent').textContent]=sessions[index];
    timeline.replaceChildren(...turns[index]);
    timeline.scrollTop=timeline.scrollHeight;
    suggestions();
  }
  all('[data-session]').forEach((b,i)=>b.onclick=()=>select(i));
  function suggestions() {
    const actions = [night?'Day mode':'Night mode',miles?'Use km':'Use miles',root.classList.contains('phone')?'Desktop view':'Mobile view'];
    $('suggestions').replaceChildren(...actions.map(action=>{
      const b=node('button',action);
      b.onclick=()=>ask(action);
      b.disabled=!!active;
      return b;
    }));
    $('usage').textContent=`${Math.min(99,8+turns[current].length)}% context`;
  }
  function busy(text) {
    active=text;
    root.classList.toggle('busy',!!text);
    $('progress').textContent=text || 'Ready';
    $('ask').querySelector('button').disabled=!!text;
    $('run').disabled=!!text;
    suggestions();
  }
  // Replaying or resetting invalidates pending work from the previous timeline.
  function sequence(steps, instant=false) {
    const id=++generation;
    function next() {
      if(id!==generation) return;
      const step=steps.shift();
      if(!step) return busy('');
      const [label,apply]=step;
      busy(label);
      if(instant) { apply(); next(); }
      else setTimeout(()=>{ if(id===generation) { apply(); next(); } },750);
    }
    next();
  }
  function config() {
    editFile('config.ts',"export const theme = 'auto';",`export const theme = '${startNight?'night':'day'}';\nexport const units = '${miles?'mi':'km'}';`);
  }
  function preview() {
    maximize('');
    $('phone').focus({preventScroll:true});
    root.querySelector('.browser').scrollIntoView({block:'nearest'});
  }
  function tests() {
    maximize('');
    sequence([['Running tests…',()=>echo('npm test')],['Testing routes…',testOutput]]);
  }
  $('run').onclick=tests;
  function reset(replay) {
    maximize(''); phone(false);
    pages=[0]; position=trail=0; startNight=night=miles=false;
    render();
    files.clear(); $('changes').replaceChildren(); $('files').disabled=true;
    log.replaceChildren(); history=[]; cursor=0; $('cmd').value=''; $('ask').reset();
    $('loading').hidden=!replay;
    turns=sessions.map(([, ,prompt])=>[node('div',prompt,'prompt')]);
    select(0);
    sequence([
      ['Planning…',()=>append(0,'I’ll build the guide and have Scout check the mobile layout.')],
      ['Building pages…',()=>{
        editFile('Trail.tsx','',`export function Trail({ trail }) {\n  return <article>\n    <Landscape trail={trail} />\n    <h1>{trail.name}</h1>\n    <Stats trail={trail} />\n  </article>;\n}`);
        editFile('trails.ts','',`export const trails = ${JSON.stringify(trails,null,2)};`);
        config();
        append(1,task('Edit','src/Trail.tsx','+7',()=>review('Trail.tsx')),'Added three routes with a shared landscape and trail stats.');
        append(0,task('Build','Create trail pages','3 files',()=>select(1)));
        shell('npm run dev'); $('loading').hidden=true;
      }],
      ['Checking mobile…',()=>{phone(true); append(2,'Checking trail navigation and title sizes.');}],
      ['Checking routes…',()=>navigate(1)],
      ['Checking routes…',()=>navigate(1)],
      ['Verifying layout…',()=>{
        navigate(1); phone(false);
        append(2,task('Browser','Three routes','✓ Passed',()=>{phone(true);preview();suggestions();}),'All titles fit and the controls stay visible.');
        append(0,task('Scout','Check mobile layout','✓ Done',()=>select(2)),task('Browser','localhost:5173','↗',preview));
        echo('npm test');
      }],
      ['Running tests…',()=>{testOutput();append(0,'The guide is ready. All three trails work on mobile and all 12 tests pass.');}]
    ],!replay);
  }
  $('reset').onclick=()=>reset(false);
  $('replay').onclick=()=>reset(true);
  function ask(request) {
    if(active || !request) return;
    const index=current;
    append(index,node('div',request,'prompt'));
    const steps=[];
    if (matchMedia('(max-width:820px)').matches) {
      root.querySelector('.tools').scrollIntoView({block:'nearest'});
    }
    const change=/night|dark|day|light|miles|km|metric|imperial|kilomet/i.test(request);
    if(change) steps.push(['Editing config.ts…',()=>{
      if(/night|dark|day|light/i.test(request)) startNight=night=/night|dark/i.test(request);
      if(/miles|km|metric|imperial|kilomet/i.test(request)) miles=/miles|imperial/i.test(request);
      config();render();output('vite  hmr update /src/config.ts','path');
      append(index,task('Edit','src/config.ts','View diff',()=>review('config.ts')));
    }]);
    if(/mobile|phone|desktop|next|previous/i.test(request)) steps.push(['Checking preview…',()=>{
      if(/mobile|phone|desktop/i.test(request)) phone(!/desktop/i.test(request));
      if(/next|previous/i.test(request)) navigate(/next/i.test(request)?1:-1);
      append(index,task('Browser',$('name').textContent,'↗',preview));
    }]);
    if(change || /test/i.test(request)) {
      steps.push(['Running tests…',()=>echo('npm test')],['Checking results…',()=>{
        testOutput(); append(index,`${change?'Updated the preview. ':''}All 12 tests pass.`);
      }]);
    }
    if(!steps.length) steps.push(['Reading prompt…',()=>append(index,'Try “make it night”, “use miles”, “next trail”, “mobile view” or “run tests” in this scripted demo.')]);
    maximize(''); sequence(steps);
  }
  $('ask').onsubmit=e=>{
    e.preventDefault();
    if(active) return;
    const input=e.target.querySelector('input');
    ask(input.value.trim());input.value='';
  };
  reset(false);
})();
