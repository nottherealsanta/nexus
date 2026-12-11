function drawTrail(canvas, trail, night) {
  const ctx = canvas.getContext('2d');
  let seed = trail + 10;
  const random = () => (seed = seed * 16807 % 2147483647) / 2147483647;
  const rect = (x,y,w,h) => ctx.fillRect(Math.round(x),Math.round(y),Math.round(w),Math.round(h));
  const palette = night ? ['#101233','#473677','#da96ac','#726392','#504875','#332f64','#1e2045','#0c102c'] : [
    ['#604478','#ff8b65','#ffdd86','#ef8565','#bc5361','#713957','#382746','#15152a'],
    ['#1f638c','#7ecbd4','#ffe8c3','#87a8b5','#648298','#355676','#21344b','#102039'],
    ['#454e71','#da8a83','#ffd39f','#c78779','#8e6871','#55455c','#293046','#101c2b']
  ][trail];
  const sky = ctx.createLinearGradient(0,0,0,180);
  sky.addColorStop(0,palette[0]); sky.addColorStop(.62,palette[1]); sky.addColorStop(1,palette[2]);
  ctx.fillStyle=sky; rect(0,0,560,300);
  ctx.fillStyle='#fff6d3';
  for(let i=0;i<(night?260:65);i++) rect(random()*560,random()*90,1,1);
  for(let y=-34;y<=34;y++) {
    const radius=Math.round(Math.sqrt(1156-y*y));
    rect(385-radius,96+y,2*radius,1);
  }
  ctx.fillStyle=night?'#d093ec25':'#ffe9af55';
  for(let i=0;i<28;i++) {
    const x=random()*600-60, y=30+random()*106;
    for(let j=0;j<6;j++) rect(x+random()*65,y+random()*6,random()*56,random()*3);
  }
  function pine(x,y,h) {
    rect(x,y-h,2,h);
    for(let j=1;j<h;j++) {
      const w=j*(.07+random()*.12);
      rect(x-w,y-h+j,2*w,2);
    }
  }
  for(let layer=0;layer<4;layer++) {
    ctx.fillStyle=palette[3+layer];
    let roughness=0;
    for(let x=0;x<560;x++) {
      const t=x+layer*113+trail*190;
      roughness=roughness*.88+random()*4-2;
      const y=134+layer*19+21*Math.sin(t/51)+6*Math.cos(t/15)+roughness-Math.abs(x-320)*.13;
      rect(x,y,1,300);
      if(layer>1 && x%3===0) pine(x,y+4,6+random()*layer*4);
    }
  }
  // Mirror the mountain ridge in broken horizontal bands of lake water.
  for(let y=194;y<300;y++) {
    const spread=(y-194)*.15;
    ctx.drawImage(canvas,0,193-(y-194)*.75,560,1,Math.floor(random()*spread)-spread, y,560+spread,1);
    ctx.fillStyle=palette[1]+'49'; rect(0,y,560,1);
    ctx.fillStyle='#ffdf9680'; rect(380+random()*50-25,y,random()*34,1);
  }
  ctx.fillStyle=palette[7];
  for(let x=0;x<560;x+=2) {
    const y=320-Math.max(0,Math.abs(x-320)-95)*.64;
    rect(x,y,2,150);
    if(random()<.36) pine(x,y+6,Math.max(8,300-y)*(.22+random()*.74));
  }
  pine(537,240,139); pine(492,253,74); pine(24,189,96);
  for(const [x,y] of [[283,71],[301,65],[310,78],[270,64]]) {
    for(let i=-4;i<5;i++) rect(x+i,y-Math.sqrt(Math.abs(i)),1,1);
  }
}
