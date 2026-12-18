import {T,V,TAU,color,curve,patch,smooth,clamp,mix,ink,satin,bell,mesh} from "./mesh.js";
import {breadth,depth as garmentDepth} from "./fit.js";
import {fitted} from "./kimono.js";
import {N} from "./humanoit/src/hair-studio/curves.js";
import {simulate,dt} from "./humanoit/src/hair-studio/dynamics.js";
import {Fibres,rng,silverSilk} from "./filaments.js";

const crown=color("#ecebf6"),violet=color("#3544ad"),shadow=color("#403c69");
const cold=color("#c6c9ec");
const pi=Math.PI, subdivision=4, stations=(N-1)*subdivision+1;

// Each full length lock has one XPBD guide with N mass points. The same
// guide transports its smaller flyaways and the layered, elliptical shell.
export function groom(parent) {
  const guides=[],segments=[],pins=[],strands=new Fibres();
  const clearances=[];
  const mat=silverSilk(),rand=rng(713);
  function add(name,pathPoints,r,h,opts={}) {
    const path=curve(pathPoints),start=guides.length, phase=rand()*TAU;
    path.arcLengthDivisions=560;
    pins.push(opts.hold??.44);
    const sections=r>15?24:r>6?18:12;
    const frames=[], basis=[];
    const hue=(opts.tint||crown).clone().lerp(cold,.037+.184*rand());
    const dim=(opts.dim??1)*(.94+.13*rand());
    const axis=opts.axis?V(...opts.axis).normalize():V(0,0,opts.rear?-1:1);
    for(let j=0;j<stations;j++) {
      const t=j/(stations-1),p=path.getPointAt(t),d=path.getTangentAt(t);
      const n=V(p.x,Math.max(p.y-21,0),p.z+15).normalize();
      n.lerp(axis,opts.flat?1:smooth(82,8,p.y)).normalize();
      let side=V().crossVectors(n,d);
      if(side.length()<.18)side.copy(frames.at(-1)?.base||V(1,0,0));
      side.addScaledVector(d,-side.dot(d)).normalize();
      if(j) {
        const prev=frames[j-1].base;
        if(side.dot(prev)<0)side.negate();
        // Use parallel transport near the part, especially when a
        // lock points directly backwards. A half turn at a pole would
        // otherwise create a visible kink on the back of the head.
        const carry=prev.clone().applyQuaternion(new T.Quaternion().setFromUnitVectors(frames[j-1].d,d));
        side.lerp(carry,.67).addScaledVector(d,-side.dot(d)).normalize();
      }
      const base=side.clone();
      const twist=(opts.roll||0)+(opts.twist??.36)*Math.sin(phase+t*4.4);
      side.applyAxisAngle(d,twist);
      const normal=V().crossVectors(d,side).normalize();
      const root=mix(opts.root??.41,1,smooth(0,opts.grow??.28,t));
      const end=1-smooth(opts.taper??.44,1,t)**1.12;
      const width=Math.max(.077,r*root*end**.67*(1+.081*Math.cos(t*8+phase)));
      const depth=Math.max(.05,h*(.54+.46*root)*end**.76);
      const rootShade=.641+.359*smooth(0,opts.lightAt??.19,t);
      const shroud=smooth(81,-22,p.y)*smooth(-151,-65,p.y);
      const shade=rootShade*dim*(.93+.07*Math.sin(phase+t*7))*(1.-.134*shroud);
      const grad=(opts.tips??.08)*smooth(opts.dye??.38,1,t);
      const baseColor=hue.clone().lerp(violet,clamp(1-(1-clamp(grad))**2.4)).multiplyScalar(shade);
      frames.push({p,d,side,normal,width,depth,base,baseColor});
      if(!(j%subdivision)){
        guides.push(...p.toArray());
        const reach=Math.abs(side.z)*width+Math.abs(normal.z)*depth;
        clearances.push({p,reach,width,front:pathPoints.at(-1)[2]>35});
      }
    }
    function onLock(a,j,extra=0){
      const {p,side,normal,width,depth}=frames[j];
      const fold=.057*Math.sin(4*a+phase+.009*j)+.032*Math.sin(7*a-phase)+.031*Math.sin(9*a+phase-.011*j);
      return p.clone().addScaledVector(side,Math.sin(a)*(width+extra))
        .addScaledVector(normal,(Math.cos(a)+fold)*depth+extra*Math.cos(a));
    }
    const shell=patch(parent,name,mat,sections,stations-1,(u,t,i,j)=>{
      const a=TAU*(u-.5);
      basis.push(...frames[j].d.toArray());
      return onLock(a,j).toArray();
    },(u,t)=>{
      const a=TAU*(u-.5),f=frames[Math.round(t*(stations-1))];
      const c=f.baseColor.clone(),pitch=Math.abs(Math.sin(a));
      const valleys=(.187+.055*Math.cos(t*5+phase))*pitch**3+.132*(1-Math.cos(a));
      const seam=.052*Math.sin(4*a+phase+.21*t)+.037*Math.sin(9*a+phase-t*.82);
      return c.lerp(shadow,clamp(valleys+seam)).multiplyScalar(1-.24*pitch**4);
    });
    const geo=shell.geometry;
    geo.setAttribute("hairAxis",new T.Float32BufferAttribute(basis,3));
    const uv=geo.attributes.uv;
    for(let k=0;k<uv.count;k++){
      const u=uv.getX(k),t=uv.getY(k);
      uv.setXY(k,phase+(u-.5)*Math.max(.25,r/9),t*path.getLength()/358+phase);
    }
    const normal=geo.attributes.normal;
    for(let j=0;j<stations;j++){
      const i=j*(sections+1),a=V().fromBufferAttribute(normal,i);
      a.add(V().fromBufferAttribute(normal,i+sections)).normalize();
      for(const k of [i,i+sections])normal.setXYZ(k,a.x,a.y,a.z);
    }
    if(pathPoints.at(-1)[2]>35&&pathPoints.at(-1)[1]<-185)
      shell.userData.sweepStart=start*subdivision;
    segments.push({start,geo,stride:sections+1});
    const amount=Math.round((opts.count??Math.round(7+r*.93))*.74);
    for(let i=0;i<amount;i++){
      const stray=rand()<.21, sign=rand()<.5?-1:1;
      const angle=(rand()-.5)*(opts.rear?5.68:3.5);
      const offset=(rand()*.42+.065)*sign;
      const amp=(stray?2.21:1)*(.32+rand()*1.72);
      const sway=sign*(stray?5:1.45)*rand(),g=rand()*TAU;
      const light=.41+rand()*.92+(stray?.127:0),rad=(.212+.291*rand()**2)*(stray?.91:1);
      const tension=rand()*.63+.24;
      strands.add((stations-1)/2,(t,k)=>{
        const j=k*2;
        const f=frames[j],a=angle+offset*(t-.52);
        const air=(.13+amp*Math.sin(t*pi)+sway*t)*(.82+.27*Math.sin(7*t+g));
        const pos=onLock(a,j,air);
        pos.addScaledVector(f.side,sway*t*t+Math.sin(6*t+g)*tension);
        pos.addScaledVector(f.d,t**3*sign*(2.7+sway*1.42));
        const side=f.side.clone().addScaledVector(f.normal,.48*Math.sin(g)).normalize()
          .multiplyScalar(rad*(.58+.42*Math.sin(t*pi))*(1-t**5));
        return {pos,side,tint:f.baseColor.clone().multiplyScalar(light),anchor:start*subdivision+3*j};
      });
    }
  }
  function dynamics() {
    const fly=strands.finish(parent,"Loose silver fibres",satin("#ffffff",{vertexColors:true,roughness:.72,transparent:true,opacity:.127,depthWrite:false}));
    const binding=new Uint32Array(strands.binding);
    fly.userData.strandGuide=binding;
    const pieces=segments.map(({start,geo,stride})=>{
      const a=geo.attributes.position;
      a.setUsage(T.DynamicDrawUsage);
      return {start,a,stride,rest:a.array.slice()};
    });
    const loose=fly.geometry.attributes.position,anchorRest=loose.array.slice();
    // Humanoit works in metres, in rig space.
    const out=Float32Array.from(guides,(v,k)=>.001*v+[0,1.61,.01][k%3]);
    const delta=new Float32Array(out.length*subdivision);
    const solver=simulate({out,holds:pins},{stiffness:73,damping:22,wind:4},
      [[0,1.621,-.002,.079,.106,.084]]);
    let budget=0,clock=0,placed=false,previous="";
    const held=[V(),V()];
    const rest=V(),point=V(),corrected=V(),gravity=V(),cuff=V(),axis=V();
    const skull=parent.parent, neck=skull.parent;
    const headOffset=skull.position, anchor=neck.position, scale=skull.scale.x;
    const rotation=parent.parent.parent.quaternion,inverse=new T.Quaternion(),last=new T.Quaternion();
    const softMax=(a,b)=>.5*(a+b+Math.sqrt((a-b)**2+11));
    function collisions(outfit,joints){
      inverse.copy(rotation).invert();
      // Prefer gravity over the rigid head rotation under the jaw. The
      // same correction goes to the guide, its shell and its loose fibres.
      for(let i=0;i<clearances.length;i++){
        const {p,reach,width,front}=clearances[i],j=i*3;
        if(p.y>-53)continue;
        point.fromArray(solver.p,j).sub(rest.fromArray(out,j)).multiplyScalar(1000).add(p);
        const unrotated=gravity.copy(point).multiplyScalar(scale).add(headOffset);
        const body=corrected.copy(unrotated).applyQuaternion(rotation);
        body.lerp(unrotated,smooth(-45,-174,p.y)*.81).add(anchor);
        const y=body.y;
        if(front){
          // The right cuff passes in front of her hair when reaching for
          // the pendant. Ease the guide around the sleeve's inner edge.
          const side=body.x<0?-1:1;
          const {wrist,elbow}=joints[side<0?0:1];
          axis.subVectors(wrist,elbow).normalize();
          const along=clamp((y-elbow.y)/Math.max(.08,axis.y),0,164);
          cuff.copy(elbow).addScaledVector(axis,along);
          const gap=body.z-cuff.z;
          const contact=smooth(99,39,Math.abs(gap))*smooth(103,15,Math.abs(y-cuff.y))*
            smooth(-109,-216,y)*smooth(.13,.62,axis.y);
          const edge=side*cuff.x-67-width;
          body.x-=side*contact*softMax(0,side*body.x-Math.max(38,edge));
        }
        const x=body.x;
        const strength=smooth(-78,-142,p.y);
        if(front){
          const nearest=Math.max(0,Math.abs(x)-width*.86);
          let high=garmentDepth*fitted(nearest/breadth,clamp(y,-342,-135))+12.7;
          if(outfit==="gothic")high=softMax(high,(62+55*smooth(-126,-214,y))*smooth(138,8,nearest));
          if(outfit==="casual")high=softMax(high,(70+47*smooth(-124,-201,y))*smooth(156,33,nearest));
          const bound=softMax(high,46.);
          body.z+=strength*softMax(0,bound+reach-body.z);
        }else{
          const back=outfit==="casual"?-123:-83;
          body.z-=strength*smooth(216,103,Math.abs(x))*softMax(0,body.z+reach-back);
        }
        body.sub(anchor).applyQuaternion(inverse).sub(headOffset).divideScalar(scale).sub(point);
        for(let k=0;k<3;k++)delta[j*subdivision+k]+=body.getComponent(k);
      }
    }
    return (seconds,acceleration,wind,outfit,joints)=>{
      budget+=Math.min(.066,seconds);
      if(placed&&previous===outfit&&last.angleTo(rotation)<.0001&&budget<dt&&
          joints.every((joint,i)=>joint.wrist.distanceToSquared(held[i])<.01))return;
      for(let i=0;i<2;i++)held[i].copy(joints[i].wrist);
      placed=true;previous=outfit;last.copy(rotation);
      while(budget>=dt){
        budget-=dt;clock+=dt;
        solver.step(clock,wind*Math.sin(clock*1.85)*1.9,[acceleration,4.31,0]);
      }
      for(let j=0;j<out.length;j+=3)for(let i=0;i<3;i++){
        delta[subdivision*j+i]=(solver.p[j+i]-out[j+i])*1000;
      }
      collisions(outfit,joints);
      for(let j=3;j<out.length;j+=3)for(let i=0;i<3;i++){
        const b=subdivision*j+i,d=3*subdivision;
        const a=delta[b-d],c=delta[b];
        const slope1=(c-delta[j%(N*3)<6?b-d:b-2*d])*.5;
        const slope2=(delta[j%(N*3)===(N-1)*3?b:b+d]-a)*.5;
        for(let k=1;k<subdivision;k++){
          const t=k/subdivision;
          delta[b-d+3*k]=mix(a,c,t*t*(3-2*t))+t*(1-t)*((1-t)*slope1-t*slope2);
        }
      }
      for(const {start,a,stride,rest} of pieces) {
        for(let j=0,k=0;j<stations;j++) {
          const n=start*subdivision+3*j;
          for(let i=0;i<stride;i++,k+=3){
            a.array[k]=rest[k]+delta[n];a.array[k+1]=rest[k+1]+delta[n+1];a.array[k+2]=rest[k+2]+delta[n+2];
          }
        }
        a.needsUpdate=true;
      }
      for(let i=0,k=0;i<binding.length;i++){
        const n=binding[i];
        for(let j=0;j<2;j++,k+=3) {
          loose.array[k]=anchorRest[k]+delta[n];loose.array[k+1]=anchorRest[k+1]+delta[n+1];
          loose.array[k+2]=anchorRest[k+2]+delta[n+2];
        }
      }
      loose.needsUpdate=true;
    };
  }
  return {add,dynamics};
}
