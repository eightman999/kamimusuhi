import {group,patch,clamp,mix,smooth,satin,ink,color,metal,jewel,oval,thread,shell,profile,TAU} from "./mesh.js";
import {clothBending} from "./humanoit/src/clothing/cloth-bending.js";
import {breadth,depth} from "./fit.js";
import {upperBody,cut,fitted} from "./kimono.js";
import {obi,belt} from "./obi.js";
import {textile} from "./textiles.js";
import {complexion} from "./skin.js";
import {tailoring} from "./looks.js";

const styles = {
  indigo:["#3b457d","#202443","#e5ecff","#b32a57","#3ddbc8"],
  miko:["#f1e9ef","#292638","#fff4f0","#8c1932","#68e3e1"],
  crimson:["#97334e","#321f3c","#ffe9dc","#f86854","#99efdc"],
  moon:["#3c3058","#171b36","#ddc8fc","#a66bdb","#ffc662"]
};
export const palettes=Object.keys(styles);
export function fabrics() {
  const materials={base:textile("#fff"),night:textile("#fff","velvet"),pearl:textile("#fff"),
    silk:textile("#fff","braid"),jade:ink("#fff"),gold:metal("#cfb293"),silver:metal("#c3b6ba"),
    skin:complexion(false),trim:textile("#1a1825","velvet"),stitch:textile("#c3b6bf")};
  let current;
  materials.change=name=>{
    if(current===name)return;
    current=name;
    (Object.hasOwn(styles,name)?styles[name]:styles.indigo).forEach((c,k)=>{
      materials[["base","night","pearl","silk","jade"][k]].color.set(c);
    });
  };
  materials.change("miko");
  return materials;
}

function sash(parent,f,s) {
  const w=7,h=20;
  const panel=patch(parent,"Floating ribbon",satin("#ffffff"),w,h,(u,v)=>[
    s*(5+56*v+Math.sin(v*7.3)*18+(u-.5)*14), -389-v*232+5*u,
    106+30*Math.sin(v*2.4)+v*73+3*Math.sin(u*3.14)],
    u=>color(u<.07||u>.93?"#e3c6c6":"#8c2035"));
  const a=panel.geometry.attributes.position,base=a.array.slice();
  const pts=new Float32Array(base.length),source=Array.from({length:a.count},(_,k)=>k*3);
  const bend=clothBending(base,source,w+1);
  return (t,move)=>{
    for(let i=0;i<a.count;i++){
      const k=i*3,r=Math.floor(i/(w+1))/h;
      pts[k]=.001*(base[k]+r*r*(Math.sin(3*t+s-2*r)*15+Math.sin(move)*15));
      pts[k+1]=.001*(base[k+1]+r*r*5*Math.sin(2.2*t-r));
      pts[k+2]=.001*(base[k+2]+r*6*Math.sin(3*t+s-3*r));
    }
    bend(pts,1,.34);
    for(let i=0;i<pts.length;i++)a.array[i]=1000*pts[i];
    a.needsUpdate=true;
    panel.geometry.computeVertexNormals();
  };
}

export function dress(body,f) {
  const robe=group(body,"Tsukishiro");
  robe.scale.set(breadth,1,depth);
  const {choker,lapels}=upperBody(robe,f);
  choker.scale.set(1/breadth,1,1/depth);
  const cross=group(robe,"Silver cross",0,-160,52.1);
  thread(cross,"Pendant",f.silver,[[0,10,-5],[0,3,0],[0,-12,11.8]],1.63,12);
  thread(cross,"Pendant arms",f.silver,[[-7.35,3,0],[0,3,0],[7.35,3,0]],1.7,6);
  jewel(cross,"Core",f.jade,[0,3,1.56],[2.9,3.3,2.48]);
  for(const s of [-1,1])
    thread(cross,"Necklace",f.silver,[[0,10,-5],[s*13,17,-10],[s*23,28,-18],[s*31,51,-58]],.61,30);
  const band=obi(robe,f);
  const {street,gothic}=tailoring(robe,cut,belt,f,(rows,x,y)=>{
    if(rows===cut)return fitted(x,y);
    return profile(rows,y,3)+profile(rows,y,2)*Math.sqrt(Math.max(0,1-(x/profile(rows,y,1))**2));
  });
  const sashGroup=group(robe,"Sash");
  const ribbons=[sash(sashGroup,f,1),sash(sashGroup,f,-1)];
  const panels=group(robe,"Pleated hakama");
  const flare=[
    [-800,217,167,-6],[-732,201,161,-4],[-644,179,151,-3],[-564,160,138,-2],
    [-492,136,119,-1],[-451,111,99,0],[-428,98,85,0],[-407,93,79,0]
  ];
  // A box-pleated skirt. The underlay peeks out through paired folds.
  function flute(u,v,shift=0) {
    const a=TAU*(u-.5),fold=24*a+.047*Math.sin(2*a)+.29*(1-v)*Math.sin(4*a);
    const crest=.27-.39*Math.cos(fold)-.36*Math.cos(2*fold)-.19*Math.cos(3*fold);
    const r=(4.5+12.4*(1-v))*crest+shift;
    const pleat=.016*Math.sin(fold)-.004*Math.sin(3*fold);
    const y=mix(-798,-408,v);
    const w=profile(flare,y,1),d=profile(flare,y,2);
    return [Math.sin(a+pleat)*(w+r),y+(1-v)*(3.39*crest+3.11*Math.cos(4*a)+5.12*Math.sin(3*a)),
      Math.cos(a+pleat)*(d+r)+profile(flare,y,3)];
  }
  patch(panels,"Pleats",f.night,384,34,(u,v)=>flute(u,v));
  for(const s of [-1,1])
    patch(panels,"Contrasting inset",f.silk,12,24,(u,v)=>{
      const spread=.0037*(1.-.44*v);
      return flute(.5+s*(1./24+(u-.5)*spread),v,1.58);
    });
  for(const [v,amt,mat] of [[0,.009,f.trim],[.039,.014,f.pearl],[.059,.004,f.silver]])
    patch(panels,"Hem",mat,384,2,(u,q)=>flute(u,v+q*amt,1.41));

  for(const s of [-1,1]){
    const leg=group(body,s<0?"Leg R":"Leg L",s*61,-648,s<0?8:-12);
    leg.scale.set(.93,1,.963);
    leg.rotation.y=s*(s<0?.147:.282);
    leg.rotation.z=s*(s<0?.014:.042);
    const hose=[[-759,25,26,-6],[-707,25,27,-11],[-635,31,35,-18],
      [-540,43,47,-14],[-476,45,46,-7],[-431,42,42,4],[-394,43,45,14],
      [-373,44,47,16],[-339,46,49,14],[-251,57,61,7],[-164,64,73,-2],
      [-71,67,82,-6],[17,65,84,0]];
    shell(leg,"Tights",f.trim,hose,{nx:54,ny:68,
      edit:([x,y,z])=>[x-s*5*Math.exp(-(((y+365)/201)**2)),y,z]});
    const shoe=[[-816,40,93,40],[-806,43,96,42],[-792,44,91,41],
      [-782,42,82,32],[-769,39,68,22],[-755,36,51,8],[-726,33,38,-8],
      [-693,34,37,-13],[-637,38,43,-17],[-597,42,48,-17],[-584,42,49,-16]];
    shell(leg,"Boots",f.night,shoe,{nx:54,ny:62,
      edit:([x,y,z],u)=>[x+1.35*Math.sin(y*.29+6*u)*smooth(-673,-730,y)*smooth(-778,-744,y),
        y,z]});
    shell(leg,"Heel",f.trim,[[-830,29,37,-9],[-825,31,36,-8],[-815,35,38,-7],[-799,39,42,-5]]);
    shell(leg,"Sole",f.trim,[[-830,34,48,88],[-827,39,63,71],
      [-817,41,96,41],[-809,44,98,40]],{nx:54,ny:11});
    shell(leg,"Welt",f.silver,[[-815,44,98,41],[-812,44.5,98.5,40]],{nx:54,ny:2});
    for(const y of [-599,-620,-701]){
      const r=profile(shoe,y,1),d=profile(shoe,y,2),z=profile(shoe,y,3);
      shell(leg,"Ankle piping",f.silk,[[y,r+2,d+2,z],[y+7,r+2,d+2,z]],{nx:48,ny:3});
      shell(leg,"Silver edge",f.silver,[[y+1,r+2.5,d+2.5,z],[y+2,r+2.5,d+2.5,z]],{nx:48,ny:2});
      jewel(leg,"Charm",f.silver,[0,y+4,z+d+4],[5,7,3]);
    }
    for(let i=0;i<4;i++)for(const sign of [-1,1]){
      const path=Array.from({length:10},(_,j)=>{
        const y=-705+17*i+1.81*j,x=sign*(14-28*j/9);
        const c=Math.sqrt(1-(x/profile(shoe,y,1))**2);
        return [x,y,profile(shoe,y,3)+profile(shoe,y,2)*c+1.8+(sign>0?1:0)];
      });
      thread(leg,"Boot lace",f.stitch,path,1.33,14);
      oval(leg,"Eyelet",f.silver,path[0],[2.77,2.82,2.1]);
    }
  }
  return (t,weight,style)=>{
    gothic.visible=style.outfit==="gothic";
    street.visible=style.outfit==="casual";
    lapels.visible=!gothic.visible&&!street.visible;
    choker.visible=lapels.visible&&style.choker!==false;
    cross.visible=!!style.cross;
    cross.position.z=gothic.visible?156:street.visible?111:52.1;
    cross.position.y=gothic.visible?-221:street.visible?-179:-160;
    cross.rotation.z=.039*Math.sin(t*1.8);
    sashGroup.visible=band.visible=!street.visible;
    if(sashGroup.visible)for(const update of ribbons)update(t,weight);
    panels.scale.y=street.visible?.85:gothic.visible?1.32:1;
    panels.position.y=-417*(1-panels.scale.y);
    panels.rotation.z=.012*Math.sin(t*1.44);
    panels.position.x=-417*Math.sin(panels.rotation.z);
  };
}
