/* Mio: shared, local canvas runtime for the studio and resident stage. */
(function installMio() {
  "use strict";
  const data = window.MIO_DATA;
  if (!data) return;
  const base = new URL(".", document.currentScript.src || location.href);
  const asset = path => window.MIO_FILES?.[path] || new URL(path, base).href;
  const clamp = (x,a,b) => Math.min(b,Math.max(a,x));
  const rad = Math.PI / 180;
  const own = (obj,key) => Object.prototype.hasOwnProperty.call(obj,key);
  const identity = [1,0,0,1,0,0];
  const multiply = ([a,b,c,d,e,f],[g,h,i,j,k,l]) =>
    [a*g+c*h,b*g+d*h,a*i+c*j,b*i+d*j,a*k+c*l+e,b*k+d*l+f];
  const project = (m,x,y) => [m[0]*x+m[2]*y+m[4],m[1]*x+m[3]*y+m[5]];
  function inverse(m,x,y) {
    const d = m[0]*m[3]-m[1]*m[2];
    return [(m[3]*(x-m[4])-m[2]*(y-m[5]))/d, (m[0]*(y-m[5])-m[1]*(x-m[4]))/d];
  }
  function transform([x,y],dx=0,dy=0,deg=0,sx=1,sy=sx,slant=0) {
    const cos = Math.cos(deg*rad), sin = Math.sin(deg*rad);
    const a = sx*cos, b = sx*sin, c = -sy*sin + slant*cos, d = sy*cos + slant*sin;
    return [a,b,c,d, x+dx-a*x-c*y,y+dy-b*x-d*y];
  }
  function editMatrix(edit,pivot) {
    if (!edit) return identity;
    return transform([pivot[0]+(edit.px||0),pivot[1]+(edit.py||0)],
      edit.x,edit.y,edit.angle,edit.scale);
  }
  const parts = new Map(data.parts.map((p,index) => {
    p.order = index;
    p.rules = Object.entries(p.when);
    return [p.id,p];
  }));
  const active = (p,state) => p.rules.every(([key,v]) =>
    Array.isArray(v) ? v.includes(state[key]) : state[key] === v);
  const visible = state => data.parts.filter(p => active(p,state));
  const defaultMotion = {breath:1, wind:1, follow:1, blink:true, tilt:0, gazeX:0, gazeY:0};
  function blank(lake=false) {
    return {version:1, choice:{...data.defaults,...(lake?data.scene:{})},
      parts:{}, joints:{}, motion:{...defaultMotion}};
  }
  function validate(value) {
    if (!value || value.version !== 1 || !value.choice || typeof value.choice !== "object") {
      throw new Error("澪の組み立て設定 JSON を指定してください");
    }
    const out = blank();
    for (const [key,val] of Object.entries(value.choice)) {
      if (!own(data.options,key) || typeof val!=="string" || !own(data.options[key],val))
        throw new Error("未対応のパーツ設定が含まれています");
      out.choice[key] = val;
    }
    if ((out.choice.armR==="heart") !== (out.choice.armL==="heart")) {
      throw new Error("ハートのポーズは両手を一緒に指定してください");
    }
    function number(v,min,max) {
      if (!Number.isFinite(v) || v<min || v>max) throw new Error("調整値が範囲外です");
      return v;
    }
    for (const [key,val] of Object.entries(value.motion || {})) {
      if (!own(defaultMotion,key)) continue;
      out.motion[key] = key==="blink" ? Boolean(val)
        : key==="tilt" ? number(val,-12,12)
        : key.startsWith("gaze") ? number(val,-1,1) : number(val,0,2);
    }
    for (const type of ["parts","joints"]) {
      for (const [key,row] of Object.entries(value[type] || {})) {
        if (type==="parts" ? !parts.has(key) : !own(data.joints,key))
          throw new Error("モデルと一致しないレイヤーがあります");
        const result = {};
        for (const [k,v] of Object.entries(row)) {
          if (k==="hidden") result.hidden = Boolean(v);
          else if (k==="scale") result.scale = number(v,.1,5);
          else if (k==="opacity") result.opacity = number(v,0,1);
          else if (k==="angle") result.angle = number(v,-180,180);
          else if (["x","y","px","py"].includes(k)) result[k] = number(v,-4096,4096);
        }
        out[type][key] = result;
      }
    }
    return out;
  }
  function setChoice(model,key,value) {
    const c=model.choice;
    if (!own(data.options,key) || !own(data.options[key],value)) return;
    if (key==="armR" || key==="armL") {
      const other = key==="armR" ? "armL" : "armR";
      if (value==="heart") c[other]="heart";
      else if (c[other]==="heart") c[other]="rest";
    }
    c[key]=value;
  }
  function preset(model,group,key) {
    if (!["looks","outfits","expressions"].includes(group) || !own(data[group],key)) return;
    if (group==="looks") model.choice={...data.defaults};
    for (const [k,v] of Object.entries(data[group][key].set)) setChoice(model,k,v);
  }
  // Enable only the switches a layer needs, leaving any already compatible artwork intact.
  function activate(model,p) {
    for (const [key,v] of p.rules) {
      const values=Array.isArray(v)?v:[v];
      if (!values.includes(model.choice[key])) setChoice(model,key,values[0]);
    }
    function reveal(edit) {
      if (!edit) return;
      delete edit.hidden;
      if (edit.opacity===0) delete edit.opacity;
    }
    reveal(model.parts[p.id]);
    for (let key=p.bone;key;key=data.joints[key].parent) reveal(model.joints[key]);
  }
  function tryOn(spec) {
    const result=blank(true);
    for (const family of ["outfits","expressions"]) if (spec[family]) preset(result,family,spec[family]);
    for (const [key,v] of Object.entries(spec.choice)) setChoice(result,key,v);
    return result;
  }
  function dynamics(state,motion,opt) {
    const live = opt.live !== false;
    const time = live ? opt.time || 0 : 0;
    const x=clamp((live ? (opt.x||0)*motion.follow : 0)+motion.gazeX,-1,1);
    const y=clamp((live ? (opt.y||0)*motion.follow : 0)+motion.gazeY,-1,1);
    const cycle = time*Math.PI/4;
    const wave = (n,phase=0) => live ? Math.sin(cycle*n+phase) : 0;
    const pulse = (at,width) => Math.exp(-1 * (((time%8)-at)/width)**2);
    const blink = motion.blink && live ?
      opt.blink ?? Math.max(pulse(2.41,.077),pulse(5.68,.083),pulse(5.985,.067)) : 0;
    const choices={...state};
    if (blink>.8) {
      for (const side of ["eyeR","eyeL"])
        if (!["happy","wink","closed"].includes(choices[side])) choices[side]="closed";
    }
    if (opt.speech && live) {
      const idx=Math.floor(time*7.5)%16;
      choices.mouth=["closed","a","i","e","i","closed","u","o","a","closed","e","i","a","u","o","closed"][idx];
    }
    return {choices,motion,live,time,wave,x,y,blink,wind:motion.wind,
      breath:wave(2)*motion.breath,sway:wave(1)*motion.wind,gesture:opt.gesture,
      tilt:motion.tilt,twitch:live ? (pulse(1.16,.15)-.52*pulse(1.33,.14)+pulse(6.4,.13)) : 0};
  }
  function skeleton(stack,model,s) {
    // The socket of the raised arm or a crossed knee is measured in that pose.
    const pivots = {};
    for (const [id,j] of Object.entries(data.joints)) pivots[id]=j.pivot;
    const fixed=new Set();
    for (const p of stack) {
      const bone=p.bone;
      if (fixed.has(bone)) continue;
      if ((p.arm && p.detail!=="finger" && p.motion!=="tassel") || /^(shin|foot)/.test(bone)) {
        pivots[bone]=p.pivot;
        fixed.add(bone);
      }
    }
    const world={}, alpha={};
    const {x,y,choices,breath,sway,wave,tilt,twitch}=s;
    for (const [id,j] of Object.entries(data.joints)) {
      const edit=model.joints[id];
      const pivot=pivots[id];
      const pt=[pivot[0]+(edit?.px||0),pivot[1]+(edit?.py||0)];
      const side=id.slice(-1), sign=side==="R"?-1:1;
      let dx=0,dy=0,angle=0,sx=1,sy=1,skew=0;
      if (id==="root") {
        dx=x*6+2.4*sway;
        dy=-breath*1.1;
      } else if (id==="body") {
        angle=x*.62+sway*.42;
        sx=1+breath*.002; sy=1+breath*.006;
      } else if (id==="head") {
        angle=tilt+2.6*x+.8*wave(1,.6)+.34*wave(3);
        dx=x*5; dy=3.8*y-1.6*breath;
        skew=-.009*x;
      } else if (id.startsWith("ear")) {
        angle=sign*(.95*wave(2,.35*sign)+twitch*(sign<0?5.8:2.7))-.42*x;
      } else if (id.startsWith("eye") && !["closed","wink","happy"].includes(choices[id])) {
        sy=1-.83*s.blink; dy=s.blink*4;
      } else if (/^(upper|elbow|hand)/.test(id)) {
        const pose=choices["arm"+side];
        if (pose!=="heart") {
          const lift=pose==="wave", rest=pose==="rest", hip=pose==="hip";
          const slow=wave(2,.32*sign);
          if (id.startsWith("upper")) {
            angle=sign*(lift ? .95 : rest||hip ? .15 : .57)*slow;
            if (s.gesture==="glasses" && sign<0) angle-=1.1;
          } else if (id.startsWith("elbow")) {
            angle=lift?3.4*wave(8,.28):rest||hip ? .18*slow:.72*slow;
            if (s.gesture==="glasses" && sign<0) angle-=3.1;
          } else if (id.startsWith("hand")) {
            angle=lift?9.5*wave(8,-.45):rest||hip ? .16*slow:1.18*wave(2,.7);
          }
        }
      } else if (id.startsWith("shin") && choices.leg==="up" && sign<0) {
        angle=.72*wave(2);
      } else if (id.startsWith("foot") && choices.leg==="sit") {
        angle=sign*.9*wave(2);
      }
      const parent=j.parent ? world[j.parent] : identity;
      world[id]=multiply(parent,multiply(editMatrix(edit,pivot),transform(pt,dx,dy,angle,sx,sy,skew)));
      alpha[id]=(j.parent?alpha[j.parent]:1)*(edit?.hidden?0:edit?.opacity??1);
    }
    return {world,pivots,alpha};
  }
  function spread(p,amount) {
    if (!amount || p.bone==="stage") return [0,0];
    const dir=p.side || (p.x+p.w/2<964?-1:1);
    const xy=({rear:[400*dir,-38],fringe:[130*dir,-196],ears:[258*dir,-65],
      eyeR:[-130,-35],eyeL:[130,-35],brows:[0,-102],mouth:[0,114],hairpins:[296,18],
      glasses:[0,198],earrings:[176*dir,102],obi:[277,15],skirt:[0,330],
      neck:[-236,74],skin:[-205,34],top:[0,72]})[p.group] ||
      (p.arm ? [dir*(p.bone.startsWith("hand")?402:298),p.bone.startsWith("hand")?138:32] :
      p.group.startsWith("Legs")?[dir*190,42]:[0,0]);
    // Keep expressions readable while the main body separates. The last part
    // of the slider then reveals the individual eyes, mouth and brows.
    const spreadAmount=["eyeR","eyeL","brows","mouth"].includes(p.group) ? Math.max(0,amount-.68)/.32 : amount;
    return xy.map(v=>spreadAmount*v);
  }
  function geometry(p,model,s,joints,explode) {
    const {wave,wind,x,y,sway,breath}=s, sign=p.side||1, phase=p.order*1.796;
    const edit=model.parts[p.id];
    const pivot=[p.pivot[0]+(edit?.px||0),p.pivot[1]+(edit?.py||0)];
    let dx=0,dy=0,angle=0,sx=1,sy=1;
    switch (p.motion) {
      case "rearCenter": angle=.22*sway; break;
      case "rear": angle=wind*.54*wave(1,.33*sign)-.41*x; break;
      case "tail": case "pony": angle=wind*1.28*wave(2,sign*.24)-.8*x; break;
      case "lock": angle=wind*.8*wave(2,-sign*.36)-.67*x; break;
      case "cheekHair": angle=wind*.21*wave(2,.3*sign); break;
      case "bang": angle=wind*.45*wave(2,.14*sign)-x*.3; break;
      case "brow": dy=-.9*breath+s.blink*1.5; break;
      case "fur": dy=s.twitch*1.45; break;
      case "tassel": angle=wind*(1.4*wave(2,sign*.2)+.32*wave(5))-.7*x; break;
      case "charm": angle=wind*1.65*wave(3,phase)-.66*x; break;
      case "hem": angle=wind*sign*.31*wave(1,.35); break;
      case "knot": dy=breath*.5; break;
      case "stageRing":
        angle=wind*4.7*wave(1)*(p.id.includes("inner")?-1:1); dx=-x*11; dy=-y*8; break;
      case "stagePanel": dx=-x*13; dy=wind*6*wave(1,phase)-y*8; break;
      case "stageProp": dy=wind*4*wave(1,.6); dx=x*9; angle=wind*1.8*wave(1); break;
      case "stageOre": dx=x*6; break;
      case "stagePetal": case "stageCrystal": {
        const petal=p.motion==="stagePetal";
        dx=wind*(petal?23:15)*wave(1,phase)+x*(petal?24:14);
        dy=wind*(petal?29:16)*wave(2,phase+1.4)+y*15;
        angle=wind*(petal?41:20)*wave(1,phase);
        break;
      }
    }
    if (p.bone==="head" && p.group==="glasses") {
      dx=x*2.1;dy=y*1.1+(s.gesture==="glasses"?-3.4:0);
    }
    let gaze;
    if (p.detail==="iris" || p.detail==="shine") {
      const lid=s.choices[p.bone];
      dx=3.65*x+.62*wave(3)+.25*wave(11);
      dy=(1.65*y+.31*wave(2))*(lid==="sleepy" ? .25 : lid==="jito" ? .55 : 1);
      if (p.detail==="shine") dx+=.45*wave(3);
      const white=parts.get(p.bone+"_"+lid+"_white");
      if (white && (dx || dy)) gaze={white,dx,dy};
    }
    if (p.detail==="finger") angle=.38*wave(3,p.finger*.3);
    const delta=spread(p,explode);
    const matrix=multiply(transform([0,0],...delta),multiply(joints.world[p.bone],
      multiply(editMatrix(edit,p.pivot),transform(pivot,dx,dy,angle,sx,sy))));
    return {p,matrix,pivot,gaze,opacity:joints.alpha[p.bone]*(edit?.hidden?0:edit?.opacity??1)};
  }
  function view(canvas,camera={}) {
    const range=({portrait:[965,803,1072,1460],face:[968,410,668,723],
      bust:[963,734,1170,1400],full:[960,1280,1760,2560],paper:[960,1280,1920,2560]})[camera.mode] ||
      [960,1280,1920,2560];
    const gutter = camera.mode==="full" ? camera.gutter||0 : 0;
    const [x,y,w,h]=range, z=Math.min(canvas.width/w,Math.max(1,canvas.height-gutter)/h)*(camera.zoom || 1);
    const sx=camera.flip?-z:z;
    return [sx,0,0,z,canvas.width/2-sx*(x-(camera.x||0)),(canvas.height-gutter)/2-z*(y-(camera.y||0))];
  }
  class Actor {
    constructor() {
      this.images=new Map();
      this.requests=new Map();
      this.frames=[];
    }
    load(i) {
      if (this.requests.has(i)) return this.requests.get(i);
      const job=new Promise((resolve,reject) => {
        const img=new Image();
        img.onload=()=>{this.images.set(i,img);resolve(img);};
        img.onerror=()=>reject(new Error(data.atlases[i].file+" を読み込めませんでした"));
        img.src=asset(data.atlases[i].file);
      });
      this.requests.set(i,job);
      job.catch(()=>this.requests.delete(i));
      return job;
    }
    async ensure(model) {
      const need=new Set(visible(model.choice).map(p=>p.tile[0]));
      // Hidden expressions can become active during a blink or speech.
      for (const p of data.parts) if (["eyeR","eyeL","mouth"].includes(p.group)) need.add(p.tile[0]);
      await Promise.all([...need].map(i=>this.load(i)));
    }
    frame(model,opt={}) {
      const s=dynamics(model.choice,model.motion,opt);
      const stack=visible(s.choices);
      const joints=skeleton(stack,model,s);
      const layers=stack.map(p=>geometry(p,model,s,joints,opt.explode||0));
      return {s,joints,layers};
    }
    // The atlas iris is cut for a centred gaze. Intersect it with the lid
    // again after automatic tracking, in eye-local space before tilt/blink.
    // User offsets still move the editable part as a whole.
    eyeTile({p,gaze:{white,dx,dy}},src) {
      const [i,u,v]=white.tile, mask=this.images.get(i);
      if (!mask) return null;
      let tile=this.eyeCanvas;
      if (!tile || tile.width<p.w || tile.height<p.h) {
        tile=this.eyeCanvas=document.createElement("canvas");
        tile.width=Math.max(48,p.w);tile.height=Math.max(32,p.h);
      }
      const ctx=tile.getContext("2d");
      ctx.clearRect(0,0,tile.width,tile.height);
      ctx.drawImage(src,p.tile[1],p.tile[2],p.w,p.h,0,0,p.w,p.h);
      ctx.globalCompositeOperation="destination-in";
      ctx.drawImage(mask,u,v,white.w,white.h,white.x-p.x-dx,white.y-p.y-dy,white.w,white.h);
      ctx.globalCompositeOperation="source-over";
      return tile;
    }
    paint(ctx,layer,camera=identity) {
      const {p,matrix,opacity}=layer;
      if (!opacity) return;
      const [i,u,v]=p.tile, src=this.images.get(i);
      if (!src) return;
      ctx.setTransform(...multiply(camera,matrix));
      ctx.globalAlpha=opacity;
      const eye=layer.gaze && this.eyeTile(layer,src);
      ctx.drawImage(eye||src,eye?0:u,eye?0:v,p.w,p.h,p.x,p.y,p.w,p.h);
    }
    draw(canvas,model,opt={}) {
      if (!canvas.width || !canvas.height) return false;
      const frame=this.frame(model,opt);
      const missing=new Set(frame.layers.map(l=>l.p.tile[0]).filter(i=>!this.images.has(i)));
      if (missing.size) {
        for (const i of missing) this.load(i).catch(()=>{});
        return false;
      }
      const camera=view(canvas,opt.camera);
      const ctx=canvas.getContext("2d");
      ctx.save();
      ctx.resetTransform();
      ctx.clearRect(0,0,canvas.width,canvas.height);
      ctx.imageSmoothingEnabled=true;
      ctx.imageSmoothingQuality=opt.quality||"high";
      this.frames=frame.layers;
      this.camera=camera;
      this.joints=frame.joints;
      for (const layer of frame.layers) {
        const {p}=layer;
        if (opt.solo && opt.solo!==p.id) continue;
        if (opt.noStage && p.bone==="stage") continue;
        let m=camera;
        if (p.id==="stage_lake" && opt.cover) {
          const z=Math.max(canvas.width/p.w,canvas.height/p.h)*1.075;
          const pan=frame.s;
          m=[z,0,0,z,(canvas.width-z*p.w)/2-z*pan.x*17,(canvas.height-z*p.h)/2-z*pan.y*13];
        }
        this.paint(ctx,layer,m);
      }
      ctx.globalAlpha=1;
      ctx.resetTransform();
      if (opt.bones) this.bones(ctx,camera,frame.joints);
      if (opt.selected) this.outline(ctx,camera,opt.selected);
      ctx.restore();
      return true;
    }
    outline(ctx,camera,id) {
      const item=this.frames.find(l=>l.p.id===id);
      if (!item) return;
      const {p,matrix,pivot}=item;
      const m=multiply(camera,matrix);
      ctx.lineWidth=1.65;
      ctx.strokeStyle="#65fff3";
      ctx.setLineDash([7,5]);
      ctx.beginPath();
      for (const [x,y] of [[0,0],[p.w,0],[p.w,p.h],[0,p.h]]) ctx.lineTo(...project(m,p.x+x,p.y+y));
      ctx.closePath();ctx.stroke();ctx.setLineDash([]);
      const [x,y]=project(m,...pivot);
      ctx.beginPath();ctx.arc(x,y,5,0,2*Math.PI);
      ctx.fillStyle="#112a40";ctx.fill();ctx.stroke();
    }
    bones(ctx,camera,joints) {
      const pts={};
      ctx.lineWidth=2.4;ctx.strokeStyle="#71fffa";ctx.fillStyle="#172c45";
      ctx.shadowColor="#172335";ctx.shadowBlur=5;
      for (const [id,{parent}] of Object.entries(data.joints)) {
        if (id==="stage") continue;
        const pt=project(multiply(camera,joints.world[id]),...joints.pivots[id]);
        pts[id]=pt;
        if (!parent) continue;
        ctx.beginPath();ctx.moveTo(...pts[parent]);ctx.lineTo(...pt);ctx.stroke();
      }
      for (const pt of Object.values(pts)) {
        ctx.beginPath();ctx.arc(...pt,5.3,0,Math.PI*2);ctx.fill();ctx.stroke();
      }
      ctx.shadowBlur=0;
    }
    pick(x,y) {
      if (!this.camera) return null;
      const probe=this.probe ||= document.createElement("canvas");
      if (probe.width!==1) probe.width=probe.height=1;
      const ctx=probe.getContext("2d",{willReadFrequently:true});
      for (let i=this.frames.length-1;i>=0;i--) {
        const {p,matrix,opacity}=this.frames[i];
        if (!opacity || p.id==="stage_lake") continue;
        const [u,v]=inverse(multiply(this.camera,matrix),x,y);
        if (u<p.x || u>=p.x+p.w || v<p.y || v>=p.y+p.h) continue;
        const [n,ax,ay]=p.tile;
        ctx.clearRect(0,0,1,1);
        const layer=this.frames[i], src=this.images.get(n);
        const eye=layer.gaze && this.eyeTile(layer,src);
        ctx.drawImage(eye||src,(eye?0:ax)+Math.floor(u-p.x),(eye?0:ay)+Math.floor(v-p.y),1,1,0,0,1,1);
        if (ctx.getImageData(0,0,1,1).data[3]>32) return p.id;
      }
      return null;
    }
  }
  window.Mio={Actor,data,parts,visible,active,activate,tryOn,asset,blank,validate,setChoice,preset,project,inverse,multiply,transform,view,installMio};
})();
