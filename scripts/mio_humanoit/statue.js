import {GLTFLoader} from "three/addons/loaders/GLTFLoader.js";
import {T,V,group,mix,mesh,ink,metal,jewel,clamp,disposeTree} from "./mesh.js";
import {loadClip} from "./humanoit/src/motion/clip.js";
import {eyeMotion} from "./humanoit/src/portrait/eye-motion.js";
import {cabochon} from "./jewelry.js";
import {expressionRig} from "./sculpt-face.js";
import {moods,neutral} from "./character.js";

const digitNames=["thumb","index","middle","ring","pinky"];
const suffix=["r","l"];
const limbNames=suffix.flatMap(side=>digitNames.flatMap(d=>[1,2,3].map(i=>d+"_0"+i+"_"+side)));
const bones=["pelvis","spine_01","spine_02","spine_03","spine_04","neck_01","neck_02","head",...limbNames];
const channels=["jawOpen","mouthCornerPullR","mouthCornerPullL","browRaiseInR","browRaiseInL"];
const zero=()=>({wave:0,welcome:0,cast:0,glasses:0,grace:0});

// Authoring space is one metre tall, the scene and cameras work in mm.
export async function createStatue(scene,binary) {
  const [asset,clip]=await Promise.all([new GLTFLoader().parseAsync(binary,""),loadClip("Idle")]);
  const root=group(scene,"Mio · portrait");
  const origin=group(root,"Figure",28,-1476,-130);
  origin.scale.setScalar(1660);
  const model=asset.scene;
  origin.add(model);
  const joint={},meshes=[];
  model.traverse(o=>{
    if(o.isBone)joint[o.name]=o;
    if(o.isSkinnedMesh){o.frustumCulled=false;meshes.push(o);}
  });
  if(!joint.head||!limbNames.every(key=>joint[key]))throw Error("Incomplete hand rig");
  // Makeup, gaze, eyelids and mouth use the head's frame in the rest sculpt.
  const attach=(name,center)=>{
    const node=group(joint[name],name+" · overlay",...center.map(v=>-v*.001));
    node.scale.setScalar(.001);
    return node;
  };
  const head=attach("head",[-16.3,858,83]);
  const apply=await expressionRig(head);
  const collar=attach("neck_01",[-13,773,70]);
  cabochon(collar,"Clasp",[-9.9,789.6,90.8],[3.04,3.18,1.6]);
  cabochon(collar,"Sea glass",[-9.6,775.45,95.66],[3.65,6.13,2.23],true);
  const paper=attach("hand_l",[23.5,615,164]);
  const charm=group(paper,"Votive",-24,675,192);
  const sheet=mesh(charm,"Washi",new T.BoxGeometry(29,66,1.1),ink("#fff8ef"));
  const red=ink("#ab2e43"),gold=metal("#c89c72");
  for(const y of [-26,-22,23])mesh(sheet,"Seal",new T.BoxGeometry(23,1.2,.74),red).position.set(0,y,.63);
  for(const y of [-11,2,15])jewel(sheet,"Diamond",gold,[0,y,.61],[4.5,6,1]);
  const tunic=meshes.find(m=>m.name==="Kimono");
  tunic.material=tunic.material.clone();
  const silk=meshes.filter(m=>m.name.endsWith("_silk"));
  const trim=tunic.material.clone();
  for(const m of silk)m.material=trim;
  const axes={};
  for(const side of suffix){
    const right=side==="r";
    const transverse=(right?V(.143,-.56,.827):V(.28,-.56,.821)).normalize();
    const dorsal=(right?V(-.39,.718,.618):V(-.042,.795,.604)).normalize();
    for(let i=0;i<5;i++){
      const get=k=>digitNames[i]+"_0"+k+"_"+side;
      for(let k=1;k<=3;k++){
        const tangent=joint[get(k===1?2:3)].position.clone().normalize();
        const inward=dorsal.clone().negate();
        // Opposition brings the thumb towards the palm rather than through
        // the index. The other hinge axes follow the local knuckle row.
        if(i===0)inward.addScaledVector(transverse,k===1?1.43:.68);
        const axis=tangent.clone().cross(inward).normalize();
        const hinge=transverse.clone().addScaledVector(tangent,-transverse.dot(tangent)).normalize();
        if(hinge.dot(axis)<0)hinge.negate();
        axes[get(k)]={axis:i?axis.lerp(hinge,.56).normalize():axis,dorsal};
      }
    }
  }
  const sample=clip.sampler({rig:{jointNames:bones,head:{rawControls:channels}},animateEyes:false});
  const gaze=eyeMotion(271);
  const e={...neutral},g=zero(),lead=zero();
  const rotations=bones.map(()=>new T.Euler()),q=new T.Quaternion();
  const state={time:0,first:true};
  function pose(dt,opts={}) {
    const {expression:mode="neutral",gesture="auto",reduced=false,pointer=null,turn=0,voice=null}=opts;
    const snap=opts.snap||reduced||state.first;
    dt=reduced?0:clamp(dt,0,.08);
    state.first=false;state.time+=dt;
    const time=reduced?0:state.time;
    const current=sample(time%clip.length);
    for(let i=0;i<rotations.length;i++)
      rotations[i].setFromQuaternion(q.fromArray(current.rotations,i*4),"ZYX");
    const target={...neutral,...(Object.hasOwn(moods,mode)?moods[mode]:{})};
    for(const k in e)e[k]=mix(e[k],target[k],snap?1:1-Math.exp(-dt*14));
    for(const k in g){
      const d=snap?1:1-Math.exp(-dt*8.94);
      lead[k]=mix(lead[k],Number(gesture===k),d);g[k]=mix(g[k],lead[k],d);
    }
    const motion=reduced?{x:0,y:0,blink:0}:gaze(dt,pointer);
    const look={x:clamp(motion.x+e.gazeX,-1,1),y:clamp(motion.y+e.gazeY,-1,1),blink:motion.blink};
    const features={...e,smile:e.smile+current.raw[1]+current.raw[2],raise:e.raise+current.raw[3],
      open:voice?voice.open:clamp(e.open+current.raw[0]),round:voice?voice.round:e.round};
    const sum=(i,j,k)=>rotations.slice(i,j).reduce((v,r)=>r[k]+v,0);
    const {wave,welcome,cast,glasses,grace}=g;
    const sway=reduced?0:1;
    const breath=Math.sin(time*1.748)*sway;
    const yaw=sum(5,8,"x")*.47+.14*look.x;
    root.rotation.y=turn;
    joint.spine_03.rotation.set(.013*breath-.035*grace,.28*sum(0,5,"x"),-.24*sum(0,5,"y"));
    joint.spine_05.position.y=.065+.00139*breath;
    joint.neck_01.rotation.set(.016*breath-.035*look.y+.028*glasses,yaw*.32,e.tilt*.32);
    joint.head.rotation.set(-sum(5,8,"z")*.4+e.pitch*.74-.054*look.y,yaw*.68,
      e.tilt*.68+.47*sum(5,8,"y")+.019*sway*Math.sin(time*.92)+.04*wave);
    joint.jaw.rotation.x=.064*features.open;
    joint.pendant.rotation.z=.037*sway*Math.sin(time*2.1)-.082*e.tilt;
    for(let i=0;i<6;i++){
      const timeOffset=time*1.54-.581*i;
      joint["tail_"+i].rotation.set(.031*sway*Math.sin(timeOffset),.047*sway*Math.sin(timeOffset+.2),
        .036*sway*Math.sin(timeOffset)+.043*wave+.045*welcome);
    }
    for(let i=0;i<2;i++){
      const side=suffix[i],sg=i?1:-1;
      joint["ear_"+side].rotation.z=sg*(.063*sway*Math.sin(time*2.5+i*.71)+.139*(opts.twitch||0)+.058*e.happy-.081*e.wide);
      for(let t=0;t<3;t++)for(let j=0;j<4;j++){
        const bone=joint["tress_"+side.toUpperCase()+"_"+t+"_"+j];
        bone.rotation.set(.009*sway*Math.cos(time*1.78-j*.64+t)-joint.head.rotation.x*.129,
          .003*sway*Math.sin(time*1.3+t+j)-yaw*.058,
          (.007+.003*t)*sg*sway*Math.sin(time*1.69+t*.65-j*.46)-e.tilt*.077);
      }
    }
    joint.upperarm_r.rotation.set(-.103*wave-.476*glasses,-.051*wave+.036*glasses,.038*wave+.078*glasses);
    joint.upperarm_l.rotation.set(-.082*welcome,-.059*cast,.01*welcome);
    joint.lowerarm_r.rotation.set(.159*wave+.352*glasses+.019*breath,-.021*wave-.022*glasses,
        .281*wave-.016*breath-.044*glasses);
    joint.lowerarm_l.rotation.set(-.011*welcome,.117*welcome+.139*cast,-.103*welcome-.12*cast);
    joint.fringe_r.rotation.set(-.054*wave+.057*glasses,.061*wave,-.342*wave+.061*glasses);
    joint.fringe_l.rotation.set(.13*welcome,-.097*cast,.143*welcome+.168*cast);
    joint.hand_r.rotation.set(.034*breath+.13*wave+.023*glasses,-.09*glasses-.201*wave,
       (.737+.126*sway*Math.sin(time*6.57))*wave+.541*glasses+.064*grace);
    joint.hand_l.rotation.set(-.284*welcome,.094*cast,-.114*cast-.073*welcome+.015*breath);
    for(const s of suffix)for(let i=0;i<5;i++)for(let k=1;k<=3;k++) {
      const name=digitNames[i]+"_0"+k+"_"+s;
      const drift=clamp(rotations[bones.indexOf(name)].z,-.21,.21)*.2*sway;
      const set=opts.fingers?.[digitNames[i]+"_"+s]??0;
      const point=glasses*(s==="r"?(i===0?.16:i===1?-.07:.69):.017);
      const bend=(s==="r"?-.08*wave+.12*grace:-.06*welcome+.11*cast)+drift+point+set;
      const flex=(i===0?[.31,.57,.504]:[.518,.862,.51])[k-1]*bend;
      const spread=(i-2.3)*(k===1?.059:0)*(s==="r"?wave:welcome+cast)*(s==="r"?-1:1);
      const {axis,dorsal}=axes[name];
      joint[name].quaternion.setFromAxisAngle(axis,flex).premultiply(q.setFromAxisAngle(dorsal,spread));
    }
    apply(features,look,opts,g,time);
    collar.children[1].visible=opts.choker!==false;
    charm.visible=cast>.018&&opts.ofuda!==false;
    charm.scale.setScalar(cast);
    charm.rotation.set(.044,.23*Math.sin(time*1.63),.34+.078*Math.sin(time*2.05));
    charm.position.y=665+7*Math.sin(time*2.4);
    const tones={indigo:["#899bd5","#b8bcff"],moon:["#857399","#d4b1ff"],crimson:["#c14663","#ffc5b2"]};
    const colors=Object.hasOwn(tones,opts.palette)?tones[opts.palette]:["#ffffff","#ffffff"];
    tunic.material.color.set(colors[0]);trim.color.set(colors[1]);
    root.updateMatrixWorld(true);
    const joints=suffix.map(s=>{
      const pos=k=>joint[k+"_"+s].getWorldPosition(V());
      return {shoulder:pos("upperarm"),elbow:pos("lowerarm"),wrist:pos("hand")};
    });
    return {time,blink:look.blink,jaw:features.open,joints,gestures:{...g},gaze:look,rotation:yaw,
      variant:"tripo",bones:Object.keys(joint).length,shift:0};
  }
  return {root,model,meshes,joint,pose,head,collar,paper,dispose:()=>disposeTree(root)};
}
