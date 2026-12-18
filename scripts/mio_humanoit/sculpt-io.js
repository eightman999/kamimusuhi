// Offline only. Export the moving features and a single skeleton, then attach
// either resolution of the existing skinned body without re-quantizing it.
import {GLTFExporter} from "three/addons/exporters/GLTFExporter.js";
import {mergeGeometries} from "three/addons/utils/BufferGeometryUtils.js";
import {T,V,smooth} from "./mesh.js";
import {createStatue} from "./statue.js";
import {targets,morphs,normalizeGeometry,checkMotion} from "./export.js";
import {fingerKeys} from "./hand-view.js";

function createArmature(c,scene){
  const source=c.meshes[0].skeleton.bones;
  const bones=source.map(n=>{
    const b=new T.Bone();
    b.name=n.name;
    b.position.copy(n.position).multiplyScalar(1.66);
    b.quaternion.copy(n.quaternion);
    return b;
  });
  for(const [i,b] of bones.entries()){
    const p=source.indexOf(source[i].parent);
    (p<0?scene:bones[p]).add(b);
  }
  scene.updateMatrixWorld(true);
  const skeleton=new T.Skeleton(bones);
  function bind(){
    bones.forEach((b,i)=>{
      source[i].position.copy(b.position).divideScalar(1.66);
      source[i].quaternion.copy(b.quaternion);
    });
    c.root.updateMatrixWorld(true);
  }
  return {source,bones,skeleton,bind};
}

function ornaments(c,scene,rig,shapes){
  const metre=new T.Matrix4().makeScale(.001,.001,.001).setPosition(-.028,1.476,.13);
  const animated=[],collection=new Map();
  function save(name,geo,mat){
    const obj=new T.SkinnedMesh(geo,mat);
    obj.name="Mio_"+name.replace(/[^a-zA-Z0-9_]+/g,"_")+"_"+scene.children.length;
    obj.bind(rig.skeleton,new T.Matrix4());
    scene.add(obj);
    if(geo.morphAttributes.position?.length)animated.push(obj);
  }
  for(const parent of [c.head,c.collar])parent.traverseVisible(o=>{
    if(!o.isMesh)return;
    const matrix=metre.clone().multiply(o.matrixWorld);
    const geo=normalizeGeometry(o.geometry.clone(),matrix);
    const base=geo.attributes.position,attr=geo.attributes.color;
    if(attr)for(let k=0;k<attr.array.length;k++)attr.array[k]=Math.min(1,Math.max(0,attr.array[k]));
    let anchor=parent===c.head?"head":"neck_01";
    for(let p=o;p&&p!==parent;p=p.parent)if(p.name==="Glasses")anchor="glasses";
    const joint=rig.bones.findIndex(b=>b.name===anchor);
    if(joint<0)throw Error(anchor);
    const ids=new Uint8Array(base.count*4),w=new Uint16Array(base.count*4);
    for(let i=0;i<base.count;i++){ids[i*4]=joint;w[i*4]=65535;}
    geo.setAttribute("skinIndex",new T.BufferAttribute(ids,4));
    geo.setAttribute("skinWeight",new T.BufferAttribute(w,4,true));
    if(shapes.has(o)){
      geo.morphTargetsRelative=true;
      geo.morphAttributes.position=shapes.get(o).map(a=>{
        a.applyMatrix4(matrix);
        for(let k=0;k<a.array.length;k++)a.array[k]-=base.array[k];
        return a;
      });
      save(o.name,geo,o.material);
    }else{
      const key=anchor+o.material.uuid+Object.keys(geo.attributes).sort().join(".");
      if(!collection.has(key))collection.set(key,{name:anchor+"_"+o.name,mat:o.material,geometry:[]});
      collection.get(key).geometry.push(geo);
    }
  });
  for(const {name,mat,geometry} of collection.values()){
    const joined=mergeGeometries(geometry,false);
    if(!joined)throw Error("Cannot join "+name);
    save(name,joined,mat);
  }
  return animated;
}

const pulse=(t,a,b,fade)=>smooth(a,a+fade,t)*(1-smooth(b-fade,b,t));
const actions={wave:"Greeting",glasses:"AdjustGlasses",welcome:"Welcome",digits:"FingerIsolation"};

function take(actor,rig,shapes,action,seconds){
  const fps=30,tracks=[],times=[],weight=[];
  const animated=action!=="digits";
  const q=new T.Quaternion(),v=V();
  const data=rig.bones.map(()=>({rot:[],pos:[],hasRot:false,hasPos:false}));
  const digits=["r","l"].flatMap(s=>fingerKeys.map(k=>k+"_"+s));
  for(let i=0;i<=seconds*fps;i++){
    const t=i/fps;
    times.push(t);
    const fade=animated?pulse(t,0,seconds,.42):1;
    const greeting=action==="wave",touch=action==="glasses";
    const blink=pulse(t,.36,.61,.105)+pulse(t,seconds-.89,seconds-.63,.12);
    const wink=greeting?pulse(t,1.52,2.42,.17):0;
    const smile=greeting?pulse(t,.54,seconds-.55,.42):0;
    const words=pulse(t,.88,1.49,.15)*(.31+.18*Math.cos(17*t));
    const values={Blink:blink,Wink_R:wink,Smile:smile*(1-wink)*(1-blink),
      JawOpen:words,MouthFunnel:!touch?pulse(t,2.59,2.99,.14)*.4:0,
      Thinking:touch?(1-blink)*pulse(t,.68,seconds-.75,.39):0};
    if(animated){
      const row=targets.map(([name])=>values[name]??0);
      const total=Math.max(1,row.reduce((a,b)=>a+b));
      weight.push(...row.map(v=>v/total));
    }
    const fingers=animated?{}:Object.fromEntries(digits.map((k,j)=>[k,.67*pulse(t,.8*j+.035,.8*j+.765,.324)]));
    const state=actor.pose(i?1/fps:0,{
      reduced:!animated,snap:i===0,fingers,
      gesture:animated&&t>.63&&t<seconds-1.1?action:"auto",
      expression:t>.67&&t<seconds-.88?(greeting?"smile":touch?"thinking":"neutral"):"neutral",
      pointer:{x:.29*Math.sin(t*1.61),y:.071*Math.sin(t*1.95)}
    });
    rig.bones.forEach((b,j)=>{
      const node=rig.source[j],d=data[j];
      const digit=/^(?:thumb|index|middle|ring|pinky)_0[123]_[rl]$/.test(b.name);
      if(!animated&&!digit)return;
      q.copy(b.quaternion).slerp(node.quaternion,fade);
      v.copy(node.position).multiplyScalar(1.66);
      if(b.name==="glasses")v.y+=.0061*state.gestures.glasses;
      v.lerp(b.position,1-fade);
      d.rot.push(...q.toArray());d.pos.push(...v.toArray());
      d.hasRot||=q.angleTo(b.quaternion)>1e-6;
      d.hasPos||=v.distanceTo(b.position)>1e-7;
    });
  }
  rig.bones.forEach((b,j)=>{
    const d=data[j];
    if(d.hasRot)tracks.push(new T.QuaternionKeyframeTrack(b.name+".quaternion",times,d.rot).optimize());
    if(d.hasPos)tracks.push(new T.VectorKeyframeTrack(b.name+".position",times,d.pos).optimize());
  });
  if(animated)for(const part of shapes)
    tracks.push(new T.NumberKeyframeTrack(part.name+".morphTargetInfluences",times,weight).optimize());
  if(!animated&&tracks.length!==30)throw Error("Missing digit channels");
  return new T.AnimationClip("Mio_"+actions[action],seconds,tracks);
}

async function exportFeatures(input){
  const actor=await createStatue(new T.Scene(),input);
  const scene=new T.Scene();
  const rig=createArmature(actor,scene);
  const map=morphs(actor);
  rig.bind();
  const shapes=ornaments(actor,scene,rig,map);
  const animations=[["wave",6],["glasses",5],["welcome",5],["digits",8]].map(([mode,len])=>take(actor,rig,shapes,mode,len));
  const binary=await new GLTFExporter().parseAsync(scene,{binary:true,trs:true,animations});
  if(!(binary instanceof ArrayBuffer)||binary.byteLength<100000)throw Error("Empty feature rig");
  return binary;
}
window.SculptIO={write:exportFeatures,verify:bytes=>checkMotion(bytes,true)};
