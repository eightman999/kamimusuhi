import {T,V} from "./mesh.js";

const colors={Wrist:"#a2b1c7",Palm:"#f2e6d9",Thumb:"#ea7c76",Index:"#edb751",
  Middle:"#3db5a3",Ring:"#6594e2",Little:"#b78bdc"};
export const fingerKeys=["thumb","index","middle","ring","pinky"];
export const fingerLabels=["親指","人差し指","中指","薬指","小指"];
const parts=["Thumb","Index","Middle","Ring","Little"];

export function handView(actor) {
  const materials=new Map();
  for(const m of actor.meshes){
    const [name,side]=m.name.split("_");
    if(!Object.hasOwn(colors,name))continue;
    const tinted=new T.MeshStandardMaterial({color:colors[name],roughness:.79});
    materials.set(m,{tinted,side,original:m.material});
  }
  let last;
  function inspect(side,tint){
    const state=side+(tint?"colored":"normal");
    if(last===state)return;
    last=state;
    actor.head.visible=actor.collar.visible=actor.paper.visible=!side;
    for(const mesh of actor.meshes){
      const record=materials.get(mesh);
      mesh.visible=!side||record?.side===side;
      if(record)mesh.material=side&&tint?record.tinted:record.original;
    }
  }
  function aim(camera,side,angle) {
    const r=side==="R";
    const target=V(...(r?[-.061,.764,.132]:[-.014,.607,.174])).multiplyScalar(1660).add(V(28,-1476,-130));
    const up=(r?V(.858,.51,.08):V(-.956,-.27,.26)).normalize();
    const width=(r?V(.13,-.59,.8):V(.27,-.56,.8)).normalize();
    const front=width.cross(up).normalize().multiplyScalar(r?1:-1).applyAxisAngle(up,angle);
    camera.position.copy(target).addScaledVector(front,2180);
    camera.up.copy(up);
    camera.lookAt(target);
  }
  function dispose(){
    for(const [mesh,p] of materials){mesh.material=p.original;p.tinted.dispose();}
  }
  return {inspect,aim,dispose};
}

export function handControls(stage,refresh) {
  const panel=stage.querySelector("#hMioHands");
  if(!panel)return null;
  const sideButtons=panel.querySelectorAll("[data-mio-hand]");
  const tint=panel.querySelector("#hMioTint");
  const fields=panel.querySelector(".mio-digits");
  const state={fingers:{},side:null,tint:true,angle:0,active:"r"};
  function select(which){
    state.side=which||null;
    if(which)state.active=which.toLowerCase();
    state.angle=0;
    for(const b of sideButtons)b.setAttribute("aria-pressed",String(b.dataset.mioHand===which));
    stage.dataset.inspection=which||"";
    for(const el of fields.querySelectorAll("input")){
      const n=el.dataset.digit;
      el.value=String(Math.round(100*(state.fingers[n+"_"+state.active]??0)));
    }
    for(const b of panel.querySelectorAll("[data-mio-side]"))
      b.setAttribute("aria-pressed",String(b.dataset.mioSide===state.active));
    refresh();
  }
  const setSide=next=>{
    state.active=next;
    select(state.side?next.toUpperCase():"");
  };
  fingerKeys.forEach((key,i)=>{
    const label=document.createElement("label");
    const slider=document.createElement("input");
    const name=document.createElement("span");
    name.textContent=fingerLabels[i];
    name.style.setProperty("--finger",colors[parts[i]]);
    slider.type="range";slider.dataset.digit=key;slider.min="-19";slider.max="76";slider.value="0";
    slider.oninput=()=>{
      state.fingers[key+"_"+state.active]=Number(slider.value)*.01;
      refresh();
    };
    label.append(name,slider);fields.append(label);
  });
  for(const b of sideButtons)b.onclick=()=>select(b.dataset.mioHand);
  for(const b of panel.querySelectorAll("[data-mio-side]"))b.onclick=()=>setSide(b.dataset.mioSide);
  tint.onchange=()=>{state.tint=tint.checked;refresh();};
  const clear=()=>{
    state.fingers={};state.active="r";tint.checked=state.tint=true;select("");
  };
  panel.querySelector("#hMioRelease").onclick=clear;
  panel.addEventListener("toggle",()=>{
    if(!panel.open&&state.side)select("");
    if(panel.open&&panel.closest("#museShell")&&matchMedia("(max-width:850px)").matches)
      panel.scrollIntoView({block:"start"});
  });
  return {state,select,clear,panel};
}
