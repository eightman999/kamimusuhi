import {T,TAU,V,group,patch,curve,clamp,mix,smooth,ink,satin,color,metal,thread,oval,jewel} from "./mesh.js";
import {tresses} from "./silhouette.js";
import {bow} from "./looks.js";
import {ear} from "./ears.js";
import {crystal,tassel,loop} from "./jewelry.js";
export {loop as meshBand};
const pi=Math.PI;

function ornaments(head) {
  const silver=metal("#e6e4f6"),gold=metal("#ffc985"),steel=metal("#625968");
  const teal=ink("#4fe4d9"),ruby=satin("#a0184a");
  const trim=group(head,"Crescent clasp",60,46,77);
  trim.rotation.z=.44;trim.rotation.y=.43;
  const crescent=[];
  for(let i=0;i<=20;i++) {
    const a=pi*(.27+i/20*1.46);
    crescent.push([10*Math.cos(a)+11,10*Math.sin(a)+4,5]);
  }
  thread(trim,"Gold moon",gold,crescent,t=>.34+2.65*Math.sin(pi*t),28,9);
  jewel(trim,"Polar star",teal,[15,4,6],[3,5,2]);
  const clips=group(head,"Twin hair pins",56,39,81);
  clips.rotation.y=.458;clips.rotation.z=.309;
  for(let i=0;i<2;i++){
    const j=i*8.7;
    const path=[[-11,j,0],[-5,j,.82],[3,j,.9],[10,j,.02]];
    thread(clips,"Barrette",steel,path,1.9,14,8);
    for(const p of [path[0],path.at(-1)])oval(clips,"Cap",steel,p,[1.83,1.83,1.83]);
    thread(clips,"Inlay",silver,path.map(([x,y,z])=>[x,y+.91,z+1.56]),.19,12,4);
  }
  const brooch=crystal(head);
  const mizuhiki=group(head,"Mizuhiki hairpin",55,39,82);
  mizuhiki.rotation.y=.46;
  for(const s of [-1,1]){
    thread(mizuhiki,"Hair stick",steel,[[-11,s*9,0],[0,0,2],[11,-s*9,0]],1.51,17);
    thread(mizuhiki,"Ribbon loop",ruby,[[0,0,3],[s*9,6.5,3],[s*14,5.2,2.5],[s*13,1,4],[0,0,3]],1.08,24);
    thread(mizuhiki,"Ribbon end",ruby,[[0,0,3],[s*6,-8,3.8],[s*7.9,-14,3]],1.2,12);
  }
  jewel(mizuhiki,"Silver centre",silver,[0,0,4],[3.1,3.71,2]);
  const tails=[];
  for(const s of [-1,1]) {
    const e=group(head,"Pendulum",s*74,-22,24);
    thread(e,"Wire",gold,[[0,0,0],[s*3,-13,2],[s*3,-24,3]],.57);
    oval(e,"Pearl",silver,[s*3,-18,3],[2,3.5,2]);
    jewel(e,"Drop",s<0?teal:ruby,[s*3,-28,3],[4.8,9,3.2]);
    tails.push(e);
  }
  const knot=group(head,"Kanzashi",92,-6,66);
  const cord=satin("#201b2c",{roughness:.49,metalness:.12});
  thread(knot,"Large loop",cord,[[0,0,0],[12,-5,3],[24,-13,7],[25,-24,10],
    [19,-29,9],[11,-26,8],[5,-15,7],[-1,0,2]],2.13,36);
  thread(knot,"Small loop",cord,[[1,0,1],[-1,-12,4],[0,-30,5],[6,-34,9],[8,-28,8],[1,-6,4]],2.17,34);
  for(const [i,x,y] of [[0,8,-73],[1,27,-62]]) {
    thread(knot,"Twisted cord",cord,[[i*3,0,0],[1+i*4,-24,2],
      [5+13*i,-58+14*i,1],[x,y,2]],2.13,24);
    tassel(knot,"Kanzashi fringe",[x,y,2],.956,i?.199:.058);
  }
  tails.push(knot);
  const ribbon=group(head,"Hair bow",82,13,64);
  ribbon.rotation.y=.52;ribbon.rotation.z=-.25;bow(ribbon,false);
  const knotBack=group(head,"Back bow",0,16,-135);
  bow(knotBack,true);
  return {tails,clips,ribbon,trim,brooch,knot,knotBack,mizuhiki};
}

export function hair(head) {
  const scalp=group(head,"Moonlight silver");
  const ears=[ear(scalp,-1),ear(scalp,1)];
  const step=tresses(scalp);
  const {tails,clips,ribbon,trim,brooch,knot,knotBack,mizuhiki}=ornaments(scalp);
  let previous=0,velocity=0;
  return (time,seconds,yaw,twitch,style,joints)=>{
    const pin=style.headAcc??"crystal";
    ribbon.visible=knotBack.visible=pin==="gothic_bow";
    trim.visible=pin==="crescent";
    clips.visible=pin==="crystal"||pin==="crescent";
    mizuhiki.visible=pin==="mizuhiki";
    brooch.visible=knot.visible=clips.visible;
    tails[0].visible=tails[1].visible=pin==="crescent"||pin==="gothic_bow";
    ears.forEach(pole=>{
      pole.visible=style.foxEars!==false;
      for(const child of pole.children)if(child.name==="Ear cuff")child.visible=style.earCuff!==false;
    });
    const v=seconds?clamp((yaw-previous)/Math.max(.012,seconds),-1.5,1.5):0;
    const accel=clamp((velocity-v)*18,-16,16);
    previous=yaw;velocity=v;
    step(seconds,accel,.69,style.outfit,joints);
    ears.forEach((m,i)=>m.rotation.z=(i?1:-1)*(.029*Math.sin(time*1.93+i)+.16*twitch));
    tails.forEach((m,i)=>m.rotation.z=.048*Math.sin(time*2.6-i)+.106*v);
  };
}
