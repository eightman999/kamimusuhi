import {T,V,clamp,group,mix,disposeTree} from "./mesh.js";
import {loadClip} from "./humanoit/src/motion/clip.js";
import {eyeMotion} from "./humanoit/src/portrait/eye-motion.js";
import {face} from "./face.js";
import {hair} from "./hair.js";
import {dress,fabrics} from "./costume.js";
import {shoulders} from "./shoulders.js";
import {buildArm} from "./arms.js";

const fingers=["index","middle","ring","pinky"];
const skeleton=["pelvis","spine_01","spine_02","spine_03","spine_04","neck_01","neck_02","head"];
for(const side of ["r","l"])for(const digit of fingers)
  for(let j=1;j<=3;j++)skeleton.push(digit+"_0"+j+"_"+side);
const channels=["jawOpen","mouthCornerPullR","mouthCornerPullL","browRaiseInR","browRaiseInL"];
export const neutral={smile:.46,open:0,round:.15,happy:0,blush:0,browTilt:0,raise:0,
  focus:0,wide:0,blinkL:0,blinkR:0,tilt:0,pitch:0,gazeX:0,gazeY:0};
export const moods={
  neutral:{},smile:{smile:.88,open:.005,blush:.35,tilt:.045},
  happy:{smile:1,open:.64,happy:1,blinkL:1,blinkR:1,blush:.61,raise:.31,tilt:-.08},
  wink:{smile:.86,blinkR:1,happy:.96,tilt:-.09,blush:.42},
  blush:{blush:1,smile:.53,browTilt:-.43,pitch:.095,gazeX:.33,gazeY:-.22,tilt:.09},
  jitome:{focus:1,smile:-.1,browTilt:.15,raise:-.43,gazeX:-.3,tilt:.05},
  thinking:{focus:.59,raise:.26,tilt:.134,smile:-.14,browTilt:-.23,gazeX:-.38,gazeY:.41},
  surprised:{wide:1,raise:.77,round:.91,open:.86,smile:0,pitch:-.07},
  angry:{browTilt:.96,raise:-.23,focus:.71,smile:-.91,blush:.46,pitch:.056},
  sad:{browTilt:-.79,raise:-.26,focus:.41,smile:-.86,pitch:.105,tilt:.059,gazeY:-.5},
  alert:{wide:.75,raise:.22,browTilt:.58,smile:-.46},
  closed:{blinkL:1,blinkR:1,smile:.32}
};
export const expressions=Object.keys(moods);

export async function createCharacter(scene) {
  const root=group(scene,"Mio"),body=group(root,"Torso");
  const neck=group(body,"Neck joint",0,-103,-8),head=group(neck,"Mio head",0,111,8);
  head.scale.setScalar(1.062);
  const f=fabrics();
  const mantle=shoulders(body,f.base),cloth=dress(body,f),arms=[-1,1].map(s=>buildArm(body,f,s));
  const locks=hair(head),[expression,clip]=await Promise.all([face(head),loadClip("Idle")]);
  const sample=clip.sampler({rig:{jointNames:skeleton,head:{rawControls:channels}},animateEyes:false});
  const gaze=eyeMotion(271);
  const e={...neutral}, gestures={wave:0,welcome:0,cast:0,glasses:0,grace:0};
  // A damped second-order reach eases the wrist into and out of each
  // pose. Both filters are convex so gesture weights cannot overshoot.
  const lead={...gestures};
  let first=true,time=0;
  const angles=skeleton.map(()=>new T.Euler());
  const rotations=new T.Quaternion();
  function pose(dt,opts) {
    const {reduced=false,expression:mode="neutral",gesture="auto",pointer=null,
           glasses=true,palette="miko",voice=null,turn=0,twitch=0}=opts;
    if(reduced)dt=0;
    dt=clamp(dt,0,.082);
    time+=dt;
    const current=sample(reduced?0:time%clip.length);
    for(let i=0;i<skeleton.length;i++)angles[i].setFromQuaternion(
      rotations.fromArray(current.rotations,4*i),"ZYX");
    const target={...neutral,...(Object.hasOwn(moods,mode)?moods[mode]:{})};
    const immediate=reduced||first||opts.snap;
    for(const key of Object.keys(e))e[key]=mix(e[key],target[key],immediate?1:1-Math.exp(-dt*14));
    const rate=immediate?1:1-Math.exp(-dt*9.22);
    for(const key of Object.keys(gestures)){
      lead[key]=mix(lead[key],+(gesture===key),rate);
      gestures[key]=mix(gestures[key],lead[key],rate);
    }
    first=false;
    const motion=reduced?{x:0,y:0,blink:0}:gaze(dt,pointer);
    const aim={blink:motion.blink,x:clamp(motion.x*.91+e.gazeX,-1,1),y:clamp(motion.y*.93+e.gazeY,-1,1)};
    const breath=(current.raw[0]-.012)/.006;
    const sum=(start,end,axis)=>angles.slice(start,end).reduce((value,row)=>value+row[axis],0);
    body.rotation.set(0,sum(0,5,"x")*.68+turn,-sum(0,5,"y")*.59);
    body.position.set(current.translations[0]*390,breath*2-8,0);
    neck.rotation.set(-sum(5,8,"z")*.66+.029-.124*aim.y+e.pitch,
      sum(5,8,"x")*.89+.218*aim.x,sum(5,8,"y")*.77+e.tilt+(reduced?0:.023*Math.sin(time*.86)));
    const features={...e,smile:e.smile+current.raw[1]+current.raw[2],
      raise:e.raise+current.raw[3],open:voice?voice.open:clamp(e.open+current.raw[0]),
      round:voice?voice.round:e.round};
    f.change(palette);
    const clock=reduced?0:time;
    expression(features,aim,glasses,gestures.glasses,opts,clock);
    cloth(clock,body.rotation.y,opts);
    // The fingertip follows the moving temple, including head tilt and gaze.
    head.updateMatrix();neck.updateMatrix();
    const temple=V(-52.4,-16.62+gestures.glasses*5,82.3).applyMatrix4(head.matrix).applyMatrix4(neck.matrix);
    const joints=arms.map((apply,i)=>{
      const curl=fingers.map((_,digit)=>[0,1,2].map(j=>angles[8+12*i+digit*3+j].z));
      return apply(clock,gestures,curl,opts,temple);
    });
    mantle(joints,opts);
    locks(clock,dt,neck.rotation.y,twitch,opts,joints);
    return {time,blink:aim.blink,jaw:features.open,joints,gestures:{...gestures},
      gaze:aim,rotation:neck.rotation.y,shift:body.position.x};
  }
  return {root,pose,head,body,dispose:()=>disposeTree(root)};
}
