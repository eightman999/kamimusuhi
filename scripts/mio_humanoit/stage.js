import {clamp} from "./mesh.js";
import {expressions} from "./character.js";
import {palettes} from "./costume.js";
import {voicePlayer,kana,analyze} from "./voice.js";
import {handControls} from "./hand-view.js";
import {createPlayer} from "./player.js";

const defaults={outfit:"sculpt",palette:"miko",glasses:true,eyewear:"half_rim",
  headAcc:"crystal",foxEars:true,earCuff:true,chain:false,choker:true,cross:false,ofuda:true,sleeves:true,view:"portrait",turn:0};
const views=["portrait","face","full"], viewLabels=["上半身","顔","全身"];
const choices={palette:palettes,view:views,outfit:["sculpt","miko","gothic","casual"],
  eyewear:["half_rim","round_gold","cyber_visor"],headAcc:["crystal","crescent","mizuhiki","gothic_bow","none"]};
const checks={Glasses:"glasses",Ears:"foxEars",EarCuff:"earCuff",Drape:"sleeves",
  Chain:"chain",Choker:"choker",Cross:"cross",Ofuda:"ofuda"};
const key="km.mio.humanoit.v1";
function stored(key) {
  try{
    const value=JSON.parse(localStorage.getItem(key));
    if(value&&typeof value==="object"&&!Array.isArray(value))return value;
  }catch{ /* Independent storage slots can be unavailable or malformed. */ }
  return null;
}
function settings() {
  const prefs={...defaults};
  let s=stored(key);
  const old=stored("km.mioWardrobe");
  if(!s){
    if(!old)return prefs;
    s={...old,eyewear:old.glasses,glasses:old.glasses!=="none",
       palette:old.outfit==="gothic"?"moon":old.outfit==="casual"?"indigo":"miko"};
  }
  if(s.outfit==="miko"&&s.sculptVersion!==1)s={...s,outfit:"sculpt"};
  // If an earlier 3D build omitted one of the accessory controls, inherit
  // just that field from the old wardrobe. Never rewrite the source keys.
  for(const prop of Object.values(checks)){
    if(typeof old?.[prop]==="boolean"&&typeof s?.[prop]!=="boolean")prefs[prop]=old[prop];
  }
  for(const [prop,list] of Object.entries(choices))if(list.includes(s[prop]))prefs[prop]=s[prop];
  for(const prop of Object.values(checks))if(typeof s[prop]==="boolean")prefs[prop]=s[prop];
  if(Number.isFinite(s?.turn))prefs.turn=clamp(s.turn,-Math.PI,Math.PI);
  return prefs;
}

function mount(stage,action) {
  const byId=id=>document.getElementById("hMio"+id);
  const canvas=byId("3d"),mode=byId("StageMode"),face=byId("FallbackImg");
  const speech=byId("Speech"), drawer=byId("Settings"), prefs=settings();
  const reduced=matchMedia("(prefers-reduced-motion: reduce)");
  let current="neutral",gesture="auto",temp="",until=0,twitch=0,stream=null;
  let active=false,paused=false,loading=false,failed=false,lost=false,dirty=true,disposed=false;
  let player=null,raf=0,last=0,lastPointer=0,pointer=null;
  const hand=handControls(stage,refresh);
  const voice=voicePlayer(msg=>{
    byId("VoiceNote").textContent=msg;
    byId("StopVoice").hidden=!voice.active;
    dirty=true;wake();
  });
  function unavailable(reason){
    stage.dataset.renderer="still";
    canvas.hidden=true;face.hidden=false;
    mode.textContent=reason;
    byId("Retry").hidden=false;
    stopTick();
    voice.stop();
  }
  async function load(){
    if(disposed||loading||player||failed)return;
    loading=true;
    mode.textContent="3Dを準備中";
    try{
      const created=await createPlayer(canvas,kind=>{
        lost=kind==="lost";
        if(lost)unavailable("描画を中断しました");
        else{
          canvas.hidden=false;last=0;dirty=true;
          mode.textContent="3Dを復元中";wake();
        }
      });
      if(disposed)created.dispose();
      else {
        player=created;
        if(!player.statue){
          if(prefs.outfit==="sculpt")prefs.outfit="miko";
          const choice=stage.querySelector('[data-mio-outfit="sculpt"]');
          if(choice)choice.hidden=true;
          const info=stage.querySelector(".mio-fit-note");
          if(info)info.textContent="新しい造形のデータが見つからないため、以前の衣装を表示しています。";
          refresh();
        }
        dirty=true;wake();
      }
    } catch {
      failed=true;
      unavailable("3Dを起動できませんでした");
    } finally{loading=false;}
  }
  function stopTick(){
    if(raf)cancelAnimationFrame(raf);
    raf=last=0;
  }
  function canDraw(){return active&&!document.hidden&&!lost&&!failed&&!disposed;}
  function wake(){
    if(!canDraw())return;
    if(!player){load();return;}
    if(!raf)raf=requestAnimationFrame(render);
  }
  function render(now){
    raf=0;
    if(!canDraw())return;
    const study=prefs.outfit==="sculpt"&&hand?.state.side;
    const still=reduced.matches||paused||!!study;
    if(!still && !dirty && now-last<30){wake();return;}
    if(!dirty && still && (!voice.active || paused))return;
    const dt=last?clamp((now-last)/1000,0,.066):0;
    last=now;
    const sample=voice.sample();
    const elapsed=stream?(now-stream.time)/1000:Infinity;
    const preview=!still && stream && elapsed<Math.min(5,stream.text.length*.105);
    const params={...prefs,expression:current,gesture:now<until?temp:gesture,
      pointer:!still&&now-lastPointer<2650?pointer:null,
      voice:sample||(preview?kana(stream.text,elapsed):null),
      twitch:now<twitch?Math.sin((twitch-now)*.02):0,
      reduced:reduced.matches,snap:still,study,angle:hand?.state.angle,
      fingers:hand?.state.fingers,tint:hand?.state.tint};
    try{
      const stats=player.draw(paused?0:dt,params);
      if(stats) {
        stage.dataset.renderer="humanoit";
        stage.dataset.expression=current;stage.dataset.gesture=params.gesture;
        stage.dataset.speech=sample?.mode||(preview?"text":"idle");
        byId("Retry").hidden=true;
        face.hidden=true;
        const label=study?(study==="R"?"右手":"左手"):paused?"一時停止":reduced.matches?"動きを軽減":preview?"文字に連動":"Humanoit 3D";
        if(mode.textContent!==label)mode.textContent=label;
        byId("3d").stats={...stats,voiceSeconds:sample?.seconds};
        document.getElementById("hAvatarBtn")?.classList.toggle("blinking",stats.blink>.53);
      }
    }catch{
      failed=true;unavailable("3Dの描画を中断しました");return;
    }
    dirty=false;
    if(!still || (voice.active&&!paused))wake();
  }
  function invalidate(){dirty=true;wake();}
  function updateVisibility() {
    const visible=canDraw();
    voice.suspend(!visible||paused);
    if(visible)invalidate();
    else stopTick();
  }
  function refresh() {
    for(const b of stage.querySelectorAll("[data-mio-palette]"))
      b.setAttribute("aria-pressed",String(b.dataset.mioPalette===prefs.palette));
    for(const b of stage.querySelectorAll("[data-mio-outfit]"))
      b.setAttribute("aria-pressed",String(b.dataset.mioOutfit===prefs.outfit));
    for(const [id,prop] of Object.entries(checks))byId(id).checked=prefs[prop];
    byId("Eyewear").value=prefs.eyewear;
    byId("Pin").value=prefs.headAcc;
    byId("Drape").disabled=prefs.outfit==="casual";
    byId("EarCuff").disabled=!prefs.foxEars;
    const sculpt=prefs.outfit==="sculpt";
    stage.dataset.variant=sculpt?"sculpt":"wardrobe";
    for(const item of stage.querySelectorAll("[data-fitted]"))item.hidden=sculpt;
    if(hand)hand.panel.hidden=!sculpt;
    byId("Turn").value=String(Math.round((hand?.state.side?hand.state.angle:prefs.turn)*180/Math.PI));
    if(byId("Zoom"))byId("Zoom").textContent=viewLabels[views.indexOf(prefs.view)];
    for(const b of stage.querySelectorAll("[data-mio-view]"))
      b.setAttribute("aria-pressed",String(b.dataset.mioView===prefs.view));
    byId("Pause").textContent=paused?"再開":"一時停止";
    byId("Pause").setAttribute("aria-pressed",String(paused));
    invalidate();
  }
  function change(patch) {
    if(hand&&(patch.view||patch.outfit)&&hand.state.side)hand.select("");
    Object.assign(prefs,patch,{sculptVersion:1});
    try{localStorage.setItem(key,JSON.stringify(prefs));}
    catch{byId("VoiceNote").textContent="このタブだけに反映しました";}
    refresh();
  }
  byId("Retry").onclick=()=>{
    if(lost) {
      try{player?.renderer.getContext().getExtension("WEBGL_lose_context")?.restoreContext();}catch{}
      return;
    }
    player?.dispose();player=null;
    failed=false;canvas.hidden=false;wake();
  };
  byId("Pause").onclick=()=>{
    paused=!paused;last=0;
    voice.suspend(paused);
    if(paused)stopTick();
    byId("Pause").textContent=paused?"再開":"一時停止";
    byId("Pause").setAttribute("aria-pressed",String(paused));
    if(!paused)invalidate();else mode.textContent="一時停止";
  };
  if(byId("Zoom"))byId("Zoom").onclick=()=>change({view:views[(views.indexOf(prefs.view)+1)%views.length]});
  for(const b of stage.querySelectorAll("[data-mio-view]"))
    b.onclick=()=>change({view:b.dataset.mioView});
  byId("Reset").onclick=()=>{
    hand?.clear();change(player&&!player.statue?{...defaults,outfit:"miko"}:defaults);
  };
  function turn(value){
    if(hand?.state.side){
      hand.state.angle=value;refresh();
    }else change({turn:value});
  }
  byId("Front").onclick=()=>turn(0);
  for(const [id,prop] of Object.entries(checks))byId(id).onchange=e=>change({[prop]:e.target.checked});
  byId("Eyewear").onchange=e=>change({eyewear:e.target.value,glasses:true});
  byId("Pin").onchange=e=>change({headAcc:e.target.value});
  for(const b of stage.querySelectorAll("[data-mio-outfit]"))b.onclick=()=>{
    const outfit=b.dataset.mioOutfit;
    change({outfit,palette:outfit==="gothic"?"moon":outfit==="casual"?"indigo":"miko",
        headAcc:outfit==="gothic"?"gothic_bow":(outfit==="miko"||outfit==="sculpt")?"crystal":"mizuhiki"});
  };
  byId("Turn").oninput=e=>turn(Number(e.target.value)*Math.PI/180);
  for(const b of stage.querySelectorAll("[data-mio-palette]"))b.onclick=()=>change({palette:b.dataset.mioPalette});
  byId("Wav").onchange=async event=>{
    const input=event.target,file=input.files[0];
    input.value="";
    if(!file)return;
    if(paused)byId("Pause").click();
    try{await voice.play(file);}
    catch{byId("VoiceNote").textContent="PCM WAVを確認してください（12 MB・60秒以内）";}
  };
  byId("Speak").onclick=()=>{
    if(paused)byId("Pause").click();
    voice.speak(speech.textContent);
  };
  byId("StopVoice").onclick=()=>voice.stop();
  function panel(open) {
    drawer.hidden=!open;
    byId(open?"AudioDrawer":"AudioBar").appendChild(byId("AudioStatus"));
    byId("WardrobeBtn").setAttribute("aria-expanded",String(open));
    if(!open)byId("WardrobeBtn").focus();
  }
  if(byId("WardrobeBtn")){
    byId("WardrobeBtn").onclick=()=>panel(drawer.hidden);
    byId("Done").onclick=()=>panel(false);
    stage.addEventListener("keydown",e=>{if(e.key==="Escape"&&!drawer.hidden)panel(false);});
  }
  for(const b of stage.querySelectorAll("[data-mio-mode],[data-mio-gesture]")) {
    const prop=b.dataset.mioMode?"mioMode":"mioGesture";
    b.onclick=()=>{
      for(const node of b.parentNode.querySelectorAll("button"))
        node.setAttribute("aria-pressed",String(node===b));
      if(prop==="mioGesture"){gesture=b.dataset[prop];temp="";until=0;}
      action(prop,b.dataset[prop]);invalidate();
    };
  }
  byId("HitHead").onclick=()=>action("pat");
  byId("HitBody").onclick=()=>action("body");
  const viewport=byId("Viewport");
  let drag=null,skipClick=false;
  viewport.addEventListener("pointerdown", e=>{
    if(!active||!e.isPrimary||e.button!==0||!player||e.target.closest("[data-fixed]"))return;
    drag={id:e.pointerId,x:e.clientX,turn:hand?.state.side?hand.state.angle:prefs.turn};
    skipClick=false;
  });
  viewport.addEventListener("pointermove",e=>{
    if(!drag||e.pointerId!==drag.id)return;
    const dx=e.clientX-drag.x;
    if(!skipClick&&Math.abs(dx)<5)return;
    skipClick=true;
    viewport.setPointerCapture(e.pointerId);
    viewport.classList.add("dragging");
    const radians=drag.turn+Math.PI*dx/Math.max(180,viewport.clientWidth*.63);
    const angle=Math.atan2(Math.sin(radians),Math.cos(radians));
    if(hand?.state.side)hand.state.angle=angle;else prefs.turn=angle;
    byId("Turn").value=String(Math.round(angle*180/Math.PI));
    invalidate();
  });
  function release(e) {
    if(!drag||e.pointerId!==drag.id)return;
    drag=null;
    viewport.classList.remove("dragging");
    if(skipClick&&!hand?.state.side)change({turn:prefs.turn});
  }
  for(const ev of ["pointerup","pointercancel","lostpointercapture"])
    window.addEventListener(ev,release);
  viewport.addEventListener("click",e=>{
    if(skipClick&&e.detail){e.stopPropagation();skipClick=false;}
  },true);
  stage.addEventListener("pointermove",e=>{
    if(!active||paused||reduced.matches||drag||e.pointerType==="touch")return;
    const r=canvas.getBoundingClientRect();
    if(!r.width||!r.height)return;
    pointer={x:clamp((e.clientX-r.left)/r.width*2-1,-1,1),
             y:clamp(.8-(e.clientY-r.top)/r.height*1.6,-1,1)};
    lastPointer=performance.now();
  },{passive:true});
  const resize=new ResizeObserver(invalidate);resize.observe(canvas);
  document.addEventListener("visibilitychange",updateVisibility);
  reduced.addEventListener("change",invalidate);
  window.addEventListener("pagehide",e=>{
    stopTick();voice.stop();
    if(!e.persisted){
      disposed=true;resize.disconnect();player?.dispose();
      document.removeEventListener("visibilitychange",updateVisibility);
      reduced.removeEventListener("change",invalidate);
    }
  });
  window.addEventListener("pageshow",updateVisibility);
  refresh();
  return {
    sync(open,expr){
      if(current!==expr){current=expr;invalidate();}
      if(active!==open){active=open;updateVisibility();}
    },
    clear(){
      voice.stop();
      stream=null;temp="";twitch=until=0;
      invalidate();
    },
    react(text,pose){
      if(voice.reading)voice.stop();
      const now=performance.now();
      stream={time:now,text};
      if(pose&&gesture==="auto"&&!reduced.matches){
        temp=pose;until=now+2130;
      }
      twitch=now+310;invalidate();
    },
    resize:invalidate
  };
}

window.MioHumanoit={mount,createPlayer,expressions,analyze};
