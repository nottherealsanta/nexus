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

const canvas = document.querySelector('canvas');
const ctx = canvas.getContext('2d');
const motion = document.querySelector('#motion');
const {sin, cos, PI, hypot} = Math;
const tau = PI * 2;
const rings = 480;
const dots = 100;
const points = [];
// Sweep a circle perpendicular to the trefoil's tangent at each sample.
for (let i = 0; i < rings; i++) {
  const t = tau * i / rings;
  const x = sin(t) + 2 * sin(2*t);
  const y = cos(t) - 2 * cos(2*t);
  const z = -sin(3*t);
  const dx = cos(t) + 4*cos(2*t);
  const dy = -sin(t) + 4*sin(2*t);
  const dz = -3*cos(3*t);
  const flat = hypot(dx, dy);
  const length = hypot(flat, dz);
  for (let j = 0; j < dots; j++) {
    const angle = tau * j / dots + 3*t;
    const u = .77*cos(angle), v = .77*sin(angle);
    points.push([x + (u*dy + v*dx*dz/length)/flat,
                 y + (v*dy*dz/length - u*dx)/flat,
                 z - v*flat/length]);
  }
}
function draw(time) {
  ctx.clearRect(0,0,704,580);
  const tilt = .32 + .21*sin(time);
  const turn = -.32 + .28*cos(time*.8);
  const roll = .42 + .18*sin(time*.7);
  const a = cos(tilt), b = sin(tilt), c = cos(turn), d = sin(turn);
  const e = cos(roll), f = sin(roll);
  ctx.fillStyle = '#ff4300';
  for (const [x,y,z] of points) {
    const px = c*x+d*z;
    const py = a*y-b*(c*z-d*x);
    const depth = b*y+a*(c*z-d*x);
    const size = 1.55 + depth*.32;
    ctx.globalAlpha = .67 + depth*.13;
    ctx.fillRect(360+88*(px*e-py*f),304+73*(px*f+py*e),size,size);
  }
}
let playing = !matchMedia('(prefers-reduced-motion: reduce)').matches;
let visible = false, frame, previous = 0, time = 0;
function animate(now) {
  if (now - previous >= 40) {
    time += Math.min(60, now - previous) * .00032;
    previous = now;
    draw(time);
  }
  frame = requestAnimationFrame(animate);
}
function update() {
  cancelAnimationFrame(frame);
  motion.classList.toggle('paused', !playing);
  motion.setAttribute('aria-label', playing ? 'Pause animation' : 'Play animation');
  if (playing && visible) frame = requestAnimationFrame(animate);
}
motion.onclick = () => { playing = !playing; update(); };
new IntersectionObserver(([entry]) => {
  visible = entry.isIntersecting;
  update();
}).observe(canvas);
new ResizeObserver(() => {
  const scale = Math.min(2, devicePixelRatio);
  canvas.width = canvas.clientWidth * scale;
  canvas.height = canvas.clientHeight * scale;
  ctx.setTransform(canvas.width/704,0,0,canvas.height/580,0,0);
  draw(time);
}).observe(canvas);
