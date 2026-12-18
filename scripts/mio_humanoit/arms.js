import {T,group,mesh,V,clamp,mix,jewel} from "./mesh.js";
import {pivot} from "./fit.js";
import {hand} from "./hand.js";
import {sleeve} from "./sleeves.js";

const angles=(x,y,z)=>new T.Quaternion().setFromEuler(new T.Euler(x,y,z,"ZXY"));
export function buildArm(body,f,s) {
  const right=s<0;
  const side=right?"r":"l";
  const anchor=group(body,"Arm "+side);
  const fingers=hand(anchor,f,s),arm=sleeve(anchor,f,s);
  const paper=group(anchor,"Votive");
  const sheet=mesh(paper,"Washi",new T.BoxGeometry(58,125,1.6),f.pearl);
  for(const y of [-47,-41,49])mesh(sheet,"Seal",new T.BoxGeometry(45,2,1),f.silk).position.set(0,y,1);
  for(const y of [-17,8,32])jewel(sheet,"Diamond",f.gold,[0,y,1],[7,11,2]);
  const start=pivot(s);
  return (t,pose,curls,style,target)=>{
    const {wave,glasses,welcome,cast}=pose;
    const hold=pose.grace;
    const bob=Math.sin(t*1.94+.3*s);
    const wrist=V(s*(168+1.32*bob),-611+1.3*bob,135+s*7+3*bob);
    const q=angles(Math.PI-.16,-s*.72,.042*s+.046*bob);
    let spread=0,bend=.16,point=0;
    function move(weight,target,rotation,fan,flex,index=0) {
      if(!weight)return;
      wrist.lerp(target,weight);q.slerp(rotation,weight);
      spread=mix(spread,fan,weight);bend=mix(bend,flex,weight);point=mix(point,index,weight);
    }
    const swing=Math.sin(t*7.2);
    // In the resting portrait one hand hovers above the collar, the
    // other lies gently across the obi. Keep the palms slightly cupped.
    const remaining=1-cast-(right?wave+glasses:welcome);
    move(clamp(hold/Math.max(.001,remaining)),right?V(-127+1.25*bob,-203+2.21*bob,146+2*bob):V(82+2*bob,-375+1.4*bob,154+2*bob),
      right?angles(-.116,2.458,-1.072-.028*bob):angles(-.023,-2.81,1.779+.034*bob),
      right?.04:.06,right?.061:.125);
    if(right){
      move(wave,V(-245+17*swing,-128+5*bob,117),angles(-.13,.15,.14-.33*swing),1,.03);
      const touch=angles(-.26,3.02,-.57);
      const reach=V(32.5,136.7,3.1).applyQuaternion(touch);
      move(glasses,target.clone().sub(reach),touch,0,.46,1);
    }else{
      move(welcome,V(316,-348+9*bob,155),angles(-.48,-.36,-1.19+.06*bob),.44,.19);
    }
    move(cast,V(s*(211+12*bob),-243+s*14,246),angles(-.51,-s*.63,-s*.29),.68,.29);
    // The wrist swings clear of the jacket on the way to the temple.
    if(right) {
      const arc=4*glasses*(1-glasses);
      wrist.z+=112*arc;
      wrist.x-=24*arc;
    }
    // Solve two fixed-length segments in the plane of the shoulder and pole.
    const direction=wrist.clone().sub(start);
    const length=clamp(direction.length(),34,443);
    direction.normalize();
    wrist.copy(start).addScaledVector(direction,length);
    const pole=V(s*(.86-(right?.367:.34)*hold),-1,-.46);
    pole.addScaledVector(direction,-pole.dot(direction)).normalize();
    const a=(length**2+234**2-210**2)/(2*length);
    const elbow=start.clone().addScaledVector(direction,a).addScaledVector(pole,Math.sqrt(234**2-a*a));
    arm(start,elbow,wrist,t,style);
    fingers(wrist,q,bend,spread,point,curls,elbow,hold);
    paper.visible=cast>.04&&style.ofuda!==false;
    paper.scale.setScalar(cast);
    paper.position.copy(wrist).add(V(s*(81+11*bob),136+14*bob,22));
    paper.rotation.set(.12,.45*Math.sin(2*t),.22*s+.1*bob);
    return {wrist,elbow,shoulder:start};
  };
}
