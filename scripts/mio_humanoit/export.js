// Offline authoring entrypoint. The resident never loads export or import code.
import {GLTFExporter} from "three/addons/exporters/GLTFExporter.js";
import {GLTFLoader} from "three/addons/loaders/GLTFLoader.js";
import {mergeGeometries} from "three/addons/utils/BufferGeometryUtils.js";
import {T,V,smooth,group} from "./mesh.js";
import {createCharacter} from "./character.js";
import {captureRig} from "./rig.js";
import {makeMap} from "./atlas.js";
import {remap} from "./charts.js";
import {palettesForGlb} from "./palette.js";
import {lighting} from "./player.js";
import {readMotion} from "./humanoit/src/motion/external.js";

export const targets=[
  ["Blink",{expression:"closed"}],
  ["Wink_R",{expression:"wink"}],
  ["Smile",{expression:"smile"}],
  ["JawOpen",{voice:{open:.96,round:0}}],
  ["MouthFunnel",{voice:{open:.66,round:1}}],
  ["Concern",{expression:"sad"}],
  ["Surprised",{expression:"surprised"}],
  ["Focus",{expression:"jitome"}],
  ["Happy",{expression:"happy"}],
  ["Angry",{expression:"angry"}],
  ["Thinking",{expression:"thinking"}],
  ["Blush",{expression:"blush"}]
];
export function morphs(c){
  const map=new Map();
  c.head.traverse(n=>{
    if(n.isMesh&&(n.parent.name==="Lips"||n.parent.name.startsWith("Eye ")||n.name==="Mio · face"))
      map.set(n,[]);
  });
  for(const [name,pose] of targets) {
    c.pose(0,{...pose,reduced:true,exportMorph:true});
    map.forEach((values,n)=>{
      const attr=n.geometry.attributes.position.clone();
      attr.name=name;
      values.push(attr);
    });
  }
  c.pose(0,{reduced:true,exportMorph:true});
  return map;
}

function reverse(geo){
    const a=geo.index.array;
    for(let i=0;i<a.length;i+=3)[a[i],a[i+1]]=[a[i+1],a[i]];
}
export function normalizeGeometry(geo,world) {
  const n=geo.attributes.position.count;
  if(!geo.index)geo.setIndex(Array.from({length:n},(_,i)=>i));
  if(!geo.attributes.normal)geo.computeVertexNormals();
  geo.applyMatrix4(world);
  const normal=geo.attributes.normal;
  for(let i=0;i<normal.count;i++){
    const v=V().fromBufferAttribute(normal,i);
    if(v.lengthSq()<.1)v.set(0,0,1);
    v.normalize();normal.setXYZ(i,v.x,v.y,v.z);
  }
  if(world.determinant()<0)reverse(geo);
  return geo;
}

function bake(c,rig,faces,atlas=null) {
  const model=new T.Scene(), container=group(model,"Mio");
  const batches=new Map(), animated=[],paint=palettesForGlb();
  container.add(rig.root);
  const identity=new T.Matrix4();
  function emit(name,geom,material) {
    const m=new T.SkinnedMesh(geom,material);
    m.name="Mio_"+name.replace(/[^a-z0-9_]+/gi,"_")+"_"+container.children.length;
    container.add(m);
    m.bind(rig.skeleton,identity);
    m.frustumCulled=false;
    if(geom.morphAttributes.position?.length)animated.push(m);
  }
  c.root.traverse(o=>{
    if(!o.isMesh)return;
    const morph=faces.get(o);
    let parent=o;
    while(parent){
      if(!parent.visible && !(morph && parent===o))return;
      parent=parent.parent;
    }
    const world=rig.metre.clone().multiply(o.matrixWorld);
    const geo=o.geometry.clone();
    geo.deleteAttribute("hairAxis");
    const pigment=geo.attributes.color;
    if(pigment) for(let k=0;k<pigment.array.length;k++)pigment.array[k]=Math.max(0,Math.min(1,pigment.array[k]));
    const tile=atlas?.subjects.get(o);
    const mat=tile?atlas.albedo:paint(o,geo);
    normalizeGeometry(geo,world);
    rig.skin(o,geo);
    if(tile){
      geo.deleteAttribute("color");
      const mirror=world.determinant()<0;
      // The UV seam list is stored in the original vertex order.
      if(mirror)reverse(geo);
      remap(o,geo,tile);
      if(mirror)reverse(geo);
    }
    if(morph){
      const base=geo.attributes.position;
      geo.morphTargetsRelative=true;
      geo.morphAttributes.position=morph.map(a=>{
        a.applyMatrix4(world);
        for(let k=0;k<a.array.length;k++)a.array[k]-=base.array[k];
        return a;
      });
      emit(o.name,geo,mat);
      if(o.name==="Mio · face"){
        // An inverted hull gives the chin a thin line even when a glTF
        // player has no postprocessing. Carry the exact same jaw keys.
        const rim=geo.clone(), normal=rim.attributes.normal, p=rim.attributes.position;
        rim.deleteAttribute("color");
        const indices=rim.index.array;
        for(let k=0;k<indices.length;k+=3)[indices[k],indices[k+1]]=[indices[k+1],indices[k]];
        for(let k=0;k<p.count;k++){
          const v=V().fromBufferAttribute(normal,k);
          const d=.00081;
          p.setXYZ(k,p.getX(k)+v.x*d,p.getY(k)+v.y*d,p.getZ(k)+v.z*d);
          normal.setXYZ(k,-v.x,-v.y,-v.z);
        }
        emit("Cheek line",rim,new T.MeshBasicMaterial({color:"#783d48",side:T.FrontSide}));
      }
    }else{
      // Preserve material identity, UVs, and vertex-colour channels.
      const key=mat.uuid+"/"+Object.keys(geo.attributes).sort().join("|");
      if(!batches.has(key))batches.set(key,{name:o.name,mat,geos:[]});
      batches.get(key).geos.push(geo);
    }
  });
  for(const {name,mat,geos} of batches.values()){
    const geom=mergeGeometries(geos,false);
    if(!geom)throw Error("Cannot combine "+name);
    emit(name,geom,mat);
  }
  return {model,animated};
}

function sampleClip(c,rig,animated,gesture,seconds) {
  const times=[],weights=[];
  const fps=30;
  const envelope=(t,a,b,d)=>smooth(a,a+d,t)*(1-smooth(b-d,b,t));
  for(let i=0;i<=seconds*fps;i++){
    const t=i/fps, norm=t/seconds;
    times.push(t);
    const greeting=gesture==="wave",grace=gesture==="grace";
    c.pose(i?1/fps:0,{
      snap:i===0,gesture:t>.78&&t<seconds-1.23?gesture:"auto",
      expression:norm>.19&&norm<.73?(greeting?"smile":grace?"blush":"thinking"):"neutral",
      pointer:{x:.38*Math.sin(t*1.64),y:.13*Math.sin(t*1.96)},
      turn:.15*Math.sin(norm*Math.PI*2)
    });
    rig.record();
    const blink=envelope(t,.34,.58,.105)+envelope(t,seconds-.81,seconds-.59,.09);
    const wink=greeting?envelope(t,1.57,2.47,.22):0;
    const smile=greeting?envelope(t,.52,seconds-.47,.41):0;
    const words=envelope(t,.83,1.56,.16)*(.29+.15*Math.cos(17*t));
    const round=envelope(t,2.65,3,.15)*.32;
    const pause=(1-blink)*envelope(t,1.06,seconds-1.12,.41);
    const values={Blink:blink,Wink_R:wink,Smile:smile*(1-wink),
      JawOpen:grace?0:words,MouthFunnel:grace?0:round,
      Blush:grace?pause:0,Thinking:!grace&&!greeting?pause:0};
    const p=targets.map(([name])=>values[name]??0);
    const total=Math.max(1,p.reduce((a,b)=>a+b));
    weights.push(...p.map(a=>a/total));
  }
  c.pose(0,{reduced:true});
  rig.solve();
  const tracks=rig.tracks(times);
  for(const part of animated)tracks.push(
    new T.NumberKeyframeTrack(part.name+".morphTargetInfluences",times,weights).optimize());
  const names={wave:"Mio_Greeting",glasses:"Mio_AdjustGlasses",grace:"Mio_HandToHeart"};
  return new T.AnimationClip(names[gesture],seconds,tracks);
}

async function write(size=0,transfer=false) {
  const scene=new T.Scene(), c=await createCharacter(scene);
  const faces=morphs(c);
  const rig=captureRig(c);
  const atlas=size?makeMap(c,size):null;
  if(atlas)console.info("UV charts",atlas.subjects.size,atlas.size,atlas.occupancy.toFixed(3));
  if(transfer){
    if(!atlas)throw Error("A transfer model needs a texture");
    return forStudio(c,rig,atlas);
  }
  const {model,animated}=bake(c,rig,faces,atlas);
  const clips=[sampleClip(c,rig,animated,"wave",6),sampleClip(c,rig,animated,"glasses",5),
    sampleClip(c,rig,animated,"grace",5)];
  const exporter=new GLTFExporter();
  const data=await exporter.parseAsync(model,{binary:true,trs:true,onlyVisible:true,animations:clips});
  if(!(data instanceof ArrayBuffer)||data.byteLength<100000)throw Error("empty glb");
  return data;
}

async function forStudio(c,rig,atlas){
  const geos=[];
  for(const [obj,tile] of atlas.subjects){
    const geo=obj.geometry.clone();
    geo.deleteAttribute("color");
    geo.deleteAttribute("hairAxis");
    remap(obj,geo,tile);
    if(obj.name==="Mio · face"){
      // Some external studios always relight uploaded faces. Give the
      // small nose and lips a continuous cheek normal, preserving positions.
      const p=geo.attributes.position,n=geo.attributes.normal;
      for(let i=0;i<p.count;i++){
        const x=p.getX(i),y=p.getY(i),z=p.getZ(i);
        const front=smooth(35,63,z)*smooth(49,18,Math.abs(x))*smooth(-81,-68,y);
        const plane=V(.0043*x,.0031*(y+18),1).normalize();
        const adjusted=V().fromBufferAttribute(n,i).lerp(plane,front*.967).normalize();
        n.setXYZ(i,adjusted.x,adjusted.y,adjusted.z);
      }
    }
    normalizeGeometry(geo,rig.metre.clone().multiply(obj.matrixWorld));
    geos.push(geo);
  }
  const merged=mergeGeometries(geos,false);
  if(!merged)throw Error("UV surface merge failed");
  const surface=new T.MeshStandardMaterial({map:atlas.map,metalness:0,roughness:.87,side:T.DoubleSide});
  const proxy=new T.Mesh(merged,surface);
  proxy.name="Mio";
  return new GLTFExporter().parseAsync(proxy,{binary:true});
}

export async function checkMotion(data,sculpt=false){
  // Humanoit's own reader must recognize the hierarchy and sample a real take.
  const motion=await readMotion(data.slice(0),"Mio.glb");
  const asset=await new GLTFLoader().parseAsync(data.slice(0),"");
  const scene=asset.scene, clips=asset.animations;
  const meshes=[], shapes=[];
  let triangles=0;
  scene.traverse(n=>{
    if(n.isSkinnedMesh){
      meshes.push(n);
      triangles+=n.geometry.index.count/3;
      if(n.morphTargetInfluences)shapes.push(n);
    }
  });
  const bones=meshes[0].skeleton.bones, jointNames=bones.map(b=>b.name);
  const guides=jointNames.filter(name=>name.startsWith("tress_")).length;
  if(guides!==(sculpt?24:50))throw Error("lost hair guides "+guides);
  const parents=bones.map(b=>bones.indexOf(b.parent));
  scene.updateMatrixWorld(true);
  const rest={rotations:new Float32Array(bones.length*4),joints:new Float32Array(bones.length*3)};
  bones.forEach((n,i)=>{
    n.getWorldQuaternion(new T.Quaternion()).toArray(rest.rotations,i*4);
    n.getWorldPosition(new T.Vector3()).toArray(rest.joints,i*3);
  });
  const reader=motion.bind({jointNames,parents},rest);
  const d=new Float64Array(bones.length*9);
  reader(1.22,d);
  if(!d.every(Number.isFinite))throw Error("invalid Humanoit take");
  const amplitude=Math.max(...Array.from(d,Math.abs));
  if(amplitude<.05)throw Error("still skeleton");
  if(shapes.length<10||clips.length!==(sculpt?4:3))throw Error("missing face or hand animation");
  const mixer=new T.AnimationMixer(scene);
  mixer.clipAction(clips[0]).play();
  const wrist=scene.getObjectByName("hand_r");
  function sample(t,key=wrist){
    mixer.setTime(t);
    scene.updateMatrixWorld(true);
    const p=key.getWorldPosition(new T.Vector3());
    for(const n of meshes){
      const a=n.geometry.attributes.position;
      n.skeleton.update();
      for(let i=0;i<a.count;i+=101){
        const v=n.getVertexPosition(i,V());
        if(!v.toArray().every(Number.isFinite)||v.length()>3)throw Error("bad vertex");
      }
    }
    return p;
  }
  const delta=sample(0).distanceTo(sample(1.8));
  if(delta<(sculpt?.035:.13))throw Error("stationary hand");
  const shapePeak=Math.max(...shapes.flatMap(s=>s.morphTargetInfluences));
  if(shapePeak<.45)throw Error("stationary eyelids");
  const labels=Object.keys(shapes[0].morphTargetDictionary);
  if(!targets.every(([name])=>labels.includes(name)))throw Error("lost names");
  for(const obj of shapes){
    for(const delta of obj.geometry.morphAttributes.position){
      if(!delta.array.every(Number.isFinite))throw Error("non finite shape");
    }
  }
  const travel={};
  const play=i=>{
    mixer.stopAllAction();
    mixer.clipAction(clips[i]).reset().play();
  };
  for(const [i,clip] of clips.entries()){
    play(i);
    const point=sculpt&&i>1?scene.getObjectByName(i===2?"hand_l":"index_03_r"):wrist;
    const initial=sample(0,point);
    const travelM=initial.distanceTo(sample(sculpt&&i===3?1.2:2.19,point));
    if(travelM<(sculpt?.012:.13))throw Error("bad wrist take "+clip.name);
    travel[clip.name]=travelM;
  }
  const renderer=new T.WebGLRenderer({antialias:true});
  renderer.setClearColor(0x293657,1);
  lighting(scene);
  renderer.setSize(672,802);
  window.renderGlb=(time,take=0)=>{
    play(take);sample(time);
    const width=sculpt?(time>1?.887:.525):(time>1?.93:.59), h=width*802/672;
    const camera=new T.OrthographicCamera(-width/2,width/2,h/2,-h/2,.1,8);
    camera.position.set(sculpt?-.028:0,1.698-h/2,3);
    renderer.render(scene,camera);
    return renderer.domElement.toDataURL("image/png").split(",")[1];
  };
  return {clips:clips.map(clip=>[clip.name,clip.duration,clip.tracks.length]),
    bones:bones.length,guides,shapes:shapes.length,labels,meshes:meshes.length,triangles,
    handDeltaM:delta,travel,shapePeak,humanoit:{frames:motion.frames,fps:motion.fps,amplitude}};
}
async function preview(data,turn=0,detail=false){
  const asset=await new GLTFLoader().parseAsync(data.slice(0),"");
  const scene=asset.scene;
  scene.rotation.y=turn;
  const height=detail?.365:.782;
  const camera=new T.OrthographicCamera(-height*.4375,height*.4375,height/2,-height/2,.1,8);
  camera.position.set(0,1.682-height/2,3);
  const stage=new T.Scene();stage.add(scene);
  const renderer=new T.WebGLRenderer({antialias:true});
  renderer.setClearColor(0x596d91,1);
  lighting(stage);renderer.setSize(1120,1280);
  renderer.render(stage,camera);
  const uri=renderer.domElement.toDataURL("image/png").split(",")[1];
  renderer.dispose();
  return uri;
}
window.MioExport={write,checkMotion,preview};
