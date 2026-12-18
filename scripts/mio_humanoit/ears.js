import {T,V,TAU,color,mesh,group,patch,satin,metal,clamp,smooth,mix,thread} from "./mesh.js";
import {Fibres,rng} from "./filaments.js";

export function ear(head,s) {
  const root=group(head,s===1?"Left fox ear":"Right fox ear",s*60,62,-9);
  root.rotation.y=s*.15;
  const rng1=rng(4371+(s+1)*471),fur=new Fibres();
  const rose=color("#ea9899"),pale=color("#f8c5c4"),shade=color("#592e46");
  const silver=color("#d2cde1"),tip=color("#8180a4"),white=color("#f5eced");
  const edge=(x,v,back=false)=>{
    // Front and back share their curved perimeter. The concha is concave,
    // with a turned-over lip under the white guard hairs.
    const h=(1-v)**.805,w=h*(19.4+31.12*smooth(0,.397,v)+5.64*Math.sin(2.63*v));
    const rim=Math.pow(Math.max(0,1-x*x),.51);
    const bend=4.6+14*v-18*v*v+8.01*Math.sin(v*2.86);
    const center=42.35*v-1.2*Math.sin(v*5);
    const dx=center+x*w, dy=102*v+12*x*h-12.3*(1-v)*(1-v);
    const dz=bend+h*(21-6*x+(back?-51*rim:rim*(14-32*rim**3)));
    return V(s*dx,dy,dz);
  };
  function coat(x,v,back=false) {
    const k=Math.abs(x);
    if(back)return silver.clone().lerp(tip,.25+.29*k+.16*Math.cos(7*v));
    const rim=smooth(.5,.83,k+.068*v);
    return rose.clone().lerp(pale,.7*smooth(.72,.13,v))
      .lerp(shade,.54*smooth(.32,.93,v)+.74*smooth(.03,.61,-x))
      .lerp(silver,rim).lerp(tip,.58*smooth(.87,1,k)+.18*v);
  }
  for(const back of [true,false]){
    patch(root,back?"Ear reverse":"Pinna",satin("#ffffff"),46,32,
      (u,t)=>edge(2*u-1,t,back).toArray(),(u,t)=>coat(2*u-1,t,back));
  }
  function wisp(p,q,bend,tint,finish,r,width=V(s,0,0),steps=6){
    fur.add(steps,t=>{
      const pos=p.clone().lerp(q,t).addScaledVector(bend,4*t*(1-t));
      return {pos,side:width.clone().multiplyScalar(r*(1-t)**.71),
        tint:tint.clone().lerp(finish,.64*t)};
    });
  }
  // Short guard hairs following the cartilage, longer ones at the base.
  for(let i=0;i<278;i++){
    const back=i%4===0, v=rng1()*.98;
    const along=i%13!==0;
    const x=(rng1()<.53?-1:1)*(along?.71+.28*rng1():.71*rng1());
    const p=edge(x,v,back),h=.26+.74*(1-v), k=back?-1:1;
    const l=(along?5.48:3.1)*(1+1.3*rng1())*h;
    const q=p.clone().add(V(s*l*(x*.231+.35+.26*(rng1()-.5)),l,k*l*(.23+.37*rng1())));
    const c=coat(x,v,back).multiplyScalar(.78+.56*rng1());
    if(!along)p.z+=k*.41;
    wisp(p,q,V(s*x*h*.78,.38,k*h),c,along?white:pale,.112+.198*rng1(),V(s,.17,k*.12),4);
  }
  // Sweep small, tapered volumes out of the inner helix. Each tuft has
  // its own silhouette and grows from the cartilage, even at grazing angles.
  const fans=[
    [-.73,.19,29,31,4.5,6.3,9.3],[-.74,.29,29,32,5.7,8.,8.2],
    [-.67,.39,25,21,6.3,6.5,6.9],[-.71,.48,17,23,4.1,7.5,4.6],
    [-.78,.31,39,24,2.8,13.,9.1],[-.74,.29,46,11,7.,16.,7.3],
    [-.7,.25,44,-5,8.7,11.4,7.7],[-.63,.214,36,-10,4.6,9.8,6.1],
    [-.59,.19,31,-17,5.6,10.1,5.9],[-.44,.13,24,-13,3.4,9.2,4.3],
    [.44,.21,13,27,1.9,6.7,6.4],[.53,.19,21,15,1.2,8.7,5.3],
    [.63,.15,19,6,2.4,7.1,6.6],[.67,.13,19,-6,6.,5.,4.2],
    [-.58,.212,49,20,5.71,16.5,5.71],[-.62,.19,33,37,-4.1,8.44,6.7],
    [-.39,.132,38,15,3.32,12.4,11.3],[-.58,.234,29,.27,7.62,14.37,10.7]
  ];
  const tuft=satin("#fff",{vertexColors:true,roughness:.81});
  for(const [x,v,dx,dy,arc,lift,w] of fans){
    const start=edge(x,v),tone=silver.clone().lerp(white,.46+.35*rng1());
    start.x-=s*3;
    start.z-=3.5;
    const normal=V(s*(-dy),dx,0).normalize();
    const shape=(t,h,k)=>{
      const reach=w*Math.max(.003,(.698+.302*Math.sin(Math.PI*.97*t))*(1-t**1.84)**.924);
      const a=t*(2.-t), swell=arc*(1.-t)*t*4;
      return start.clone().addScaledVector(V(s*dx,dy,lift),t)
        .addScaledVector(normal,h*reach+swell)
        .add(V(0,0,12.71*a+k*reach*.61-2.*t*t));
    };
    patch(root,"Snow tuft",tuft,12,14,(u,t)=>shape(t,Math.cos(u*TAU),Math.sin(u*TAU)).toArray(),
      (u,t)=>tone.clone().lerp(tip,clamp(.14+.35*(1-t)**2+.18*Math.abs(Math.cos(u*TAU))+
        .09*Math.cos(u*TAU*5+.26*t))).multiplyScalar(.81+.33*t));
    for(let i=0;i<12;i++){
      const front=i%5!==0;
      const theta=TAU*(front?rng1()*.5:rng1()),shift=(rng1()-.5)*.83;
      const scatter=rng1()**2,r=.175+rng1()**1.6*.348;
      const a=1+.411*scatter;
      const tint=tone.clone().lerp(tip,rng1()*.44);
      const end=V(s*(rng1()-.31)*10.,(rng1()-.5)*10.,(rng1()-.5)*4);
      fur.add(8,t=>{
        const p=shape(t,Math.cos(theta+t*shift)*a,Math.sin(theta+t*shift)*a);
        p.addScaledVector(end,t*t*scatter);
        const side=normal.clone().multiplyScalar(r*(1-t)**.836);
        return {pos:p,side,tint:tint.clone().lerp(white,.74*t)};
      });
    }
  }
  const coatMat=satin("#fff",{vertexColors:true,metalness:0,roughness:.94,
    transparent:true,opacity:.29,depthWrite:false});
  fur.finish(root,"Ear fluff",coatMat);
  if(s===1)for(const v of [.4,.454]){
    const ring=Array.from({length:25},(_,i)=>{
      const a=i/24*TAU;
      const base=edge(.994,v);
      return [base.x+5.44*Math.sin(a),base.y-1.38*Math.cos(a),base.z+8.1*Math.cos(a)];
    });
    thread(root,"Ear cuff",metal("#c7b3ae"),ring,.92,28,7);
  }
  return root;
}
