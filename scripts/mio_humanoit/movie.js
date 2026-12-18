// Local render harness. Every frame runs the same 3D rig and physics as
// the resident. The lake and particles are scenery behind the WebGL canvas.
window.movie=async function(svg,size,fps,voiceSamples) {
  const plate=document.createElement("canvas");plate.width=size;plate.height=size;
  const ctx=plate.getContext("2d",{alpha:false});
  const backdrop=new Image();
  backdrop.src="data:image/svg+xml;charset=utf-8,"+encodeURIComponent(svg);
  await backdrop.decode();
  surface.style.width=size+"px";surface.style.height=size+"px";
  const speech=voiceSamples?window.MioHumanoit.analyze(new Float32Array(voiceSamples)):null;
  function smooth(x){const a=Math.max(0,Math.min(1,x));return a*a*(3-2*a);}
  const gradient=ctx.createRadialGradient(.5*size,.4*size,.34*size,.5*size,.4*size,.8*size);
  gradient.addColorStop(0,"#0e1f3c00");gradient.addColorStop(1,"#0a1423bd");
  const at=(t,a,b)=>smooth((t-a)/(b-a));
  const envelope=(t,start,end,w)=>at(t,start,start+w)*(1-at(t,end-w,end));
  const cos=Math.cos,sin=Math.sin;
  window.nextFrame=(index,quality="jpeg")=>{
    const t=index/fps;
    const greeting=envelope(t,2.04,6.09,.91);
    const closeup=envelope(t,6.04,11.34,1.45);
    const turn=-.726+.77*at(t,.03,2.76)-.12*greeting+.52*envelope(t,4.8,8.66,1.59)
      -.29*envelope(t,8.09,12.1,1.72)-.77*at(t,11.1,14);
    const gesture=t<1.84||t>11.17?"grace":t>2.55&&t<4.8?"wave":t>6.63&&t<8.68?"glasses":"auto";
    const expression=t<1.22?"neutral":t<3.54?"smile":t<4.12?"wink":t<6.33?"smile":
      t<8.49?"thinking":t<9.36?"blush":t<10.36?"smile":t<11.19?"happy":t<12.81?"smile":"neutral";
    const H=861+123*greeting-323*closeup;
    const portrait=1-smooth((H-528)/314);
    const framing={height:H,x:-26*greeting-6*sin(t*1.17),
      y:237-.5*H+6*greeting-18*portrait};
    const pointer={x:.14*sin(t*1.49)-.24*turn,y:.074*cos(t*1.82)};
    const sample=speech&&t<speech.length?speech.sample(t).raw:null;
    const voice=sample?{open:sample[0]*.73,round:sample[1]}:null;
    const stats=player.draw(1/fps,{framing,resolution:1,gesture,expression,turn,pointer,voice,
      twitch:.67*envelope(t,3.61,3.98,.14)+.57*envelope(t,10.31,10.64,.13)});
    if(!stats||stats.variant!=="tripo"||stats.triangles<600000)throw Error("Missing 3D scene");
    ctx.fillStyle="#1e314e";ctx.fillRect(0,0,size,size);
    ctx.drawImage(backdrop,-size*.053,-size*.006,size*1.1,size*1.012);
    for(let i=0;i<90;i++){
      const x=size*((i*.381966+.021*sin(t*.65+i)+.145)%1);
      const y=size*((i*.728661+1-t*.021)%1);
      const r=size*(.00038+.0012*(.5+.5*cos(i*71)));
      ctx.globalAlpha=.56*(.55+.45*sin(i*4.55+t*1.5));
      ctx.fillStyle=i%3?"#d5edff":"#ffe2a8";
      ctx.beginPath();ctx.arc(x,y,r,0,Math.PI*2);ctx.fill();
    }
    ctx.globalAlpha=1;
    ctx.drawImage(surface,0,0);
    ctx.fillStyle=gradient;ctx.fillRect(0,0,size,size);
    return plate.toDataURL("image/"+quality,.978).split(",")[1];
  };
};
