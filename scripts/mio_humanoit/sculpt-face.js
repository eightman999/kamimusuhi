import {ink,metal,thread,group,patch,oval} from "./mesh.js";
import {makeEye} from "./eyes.js";
import {mouth} from "./face.js";
import {eyeglasses} from "./glasses.js";
import {crystal} from "./jewelry.js";

function plane(u,v){
  return 123.78-.209*(Math.abs(u)-3)-.0042*u*u+.031*u+
       .26*Math.max(v,0)+.009*Math.max(v,0)**2+.014*Math.min(v,0)**2;
}

export async function expressionRig(anchor) {
  const face=group(anchor,"Eyelids",-16.42,862,0);
  face.rotation.z=Math.atan(.073);
  const eyes=group(face,"Gaze",0,5.82,0);
  eyes.scale.set(.688,.642,.711);
  const depth=(x,y)=>(plane(.688*x,.642*y+5.82)+.51)/.711;
  const [right,left]=await Promise.all([makeEye(eyes,-1,{depth}),makeEye(eyes,1,{depth})]);
  const smile=group(face,"Muzzle",-.02,-32.22,0);
  smile.scale.set(.678,.643,.641);
  const lips=group(smile,"Articulation",0,56.33,0);
  const lip=mouth(lips,(x,y)=>{
    const dx=x*.678,dy=(y+56.33)*.643+.28;
    return (126.80+.729*dy-.0259*dx*dx+.035*dx)/.641;
  });
  const bridge=group(face,"Spectacles",0,8.36,50.61);
  bridge.scale.set(.666,.734,.967);
  const glasses=eyeglasses(bridge);
  function gleam(name,tone,w,h,point){
    const surface=patch(face,name,ink(tone,{depthWrite:false}),w,h,point);
    surface.renderOrder=2;
  }
  const nose=(x,y,z,h,w,c)=>gleam("Soft light",c,19,4,(u,v)=>
    [x+(u-.5)*w,y+(v-.5)*h*Math.sin(u*Math.PI)**.72,z+.036*(1-4*(u-.5)**2)]);
  nose(-.52,-15.68,135.56,2.81,1.21,"#fffdf9");
  nose(.1,-18.75,134.99,1.1,.33,"#c27471");
  for(const s of [-1,1]){
    for(const [u,v,w,h] of [[23.4,-10.2,2.85,.7],[25.84,-10.36,.62,.63]]){
      gleam("Pearl light","#fffdfb",15,3,(t,a)=>{
        const x=s*(u+w*(t-.5)),y=v+h*(a-.5)*Math.sin(t*Math.PI);
        return [x,y,plane(x,y)+.65];
      });
    }
  }
  const hairpin=crystal(anchor);
  hairpin.position.set(54.5,882.4,106.88);hairpin.scale.set(.87,.804,.74);
  hairpin.rotation.y=.386;
  const pins=group(anchor,"Hairpins");
  const trim=metal("#5f5063"), bright=ink("#fff7ee");
  for(const d of [0,7.55]){
    const points=[[14.5,899.9+d,133.2-d*.31],[20.1,902.2+d,129.8-d*.13],[26.4,905+d,124-d*.24],[30.7,906.6+d,119.4-d*.23]];
    thread(pins,"Enamel slide",trim,points,1.11,24,10);
    thread(pins,"Silver inlay",bright,points.map(([x,y,z])=>[x,y+.34,z+1.12]),.23,18,7);
    for(const p of [points[0],points[3]])oval(pins,"Pin cap",trim,p,[1.18,1.11,1.19]);
  }
  return (e,look,opts,g,time)=>{
    right(look,Math.max(look.blink,e.blinkR),e);
    left(look,Math.max(look.blink,e.blinkL),e);
    lip(e);
    glasses(opts.glasses!==false,g.glasses,opts.eyewear,opts,time);
    hairpin.visible=opts.headAcc!=="none";
  };
}
