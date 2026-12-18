// Mio's head has its own sections rather than human landmark proportions.
// x and y are in head-local mm. The facial features share the same
// continuous surface in both profile and front views.
import {T,V,TAU,clamp,mix,smooth,bell,group,patch,profile,color,ink,oval} from "./mesh.js";
import {makeEye} from "./eyes.js";
import {eyeglasses} from "./glasses.js";
import {complexion} from "./skin.js";

const pi=Math.PI;
// height, half breadth, z at centre, z at the cheek silhouette, occiput
const headRows=[
 [-81.8,.02,62.5,62.49,62.47],[-81.15,2.8,65.71,60.08,55.22],
 [-79.1,7.54,68.82,55.53,42.7],[-75.2,16.61,70.31,46.83,23.1],
 [-70,26.72,71.53,35.9,4.1],[-63.6,37.24,72.86,23.13,-15.5],
 [-56.2,46.76,73.93,12.2,-37.1],[-48,54.16,74.5,3.4,-56.1],
 [-37.4,61.24,76.12,-1.6,-69.7],[-24,67.1,76.46,-6,-79.3],
 [-6,70.86,76.7,-8.15,-86.5],[15,72.8,77.34,-8.5,-91],
 [36,73.48,76.82,-9.2,-91.6],[58,70.1,72.11,-10.9,-87.3],
 [80,59.25,59.1,-13,-76.8],[99,40.58,36.62,-15,-58.99],
 [110,21.47,13.3,-17,-40.6],[114.07,0,-18,-18,-18]
];
function section(y) {
  return [profile(headRows,y,1),profile(headRows,y,2),
          profile(headRows,y,3),profile(headRows,y,4)];
}
function facialPlane(x,y,row) {
  const [width,front,side]=row, a=Math.abs(x);
  const tx=clamp(a/Math.max(.001,width));
  // A very shallow forehead and cheeks transition into rounded temples.
  const power=.295+.205*smooth(49,101,y)+.147*smooth(-42,-80,y);
  const base=side+(front-side)*Math.pow(1-tx*tx,power);
  const socket=-1.57*bell((a-33)/23.,(y+10)/11.7);
  const cheek=2.74*bell((a-31.8)/24.,(y+32)/15.1);
  const bridge=1.44*bell(x/7.71,(y+22.7)/13.71);
  const tip=(6.76*bell(x/5.37,(y+34.82)/(y<-34.82?4.6:11.3))
    +1.35*bell(x/7.8,(y+37.9)/4.45));
  const chin=-1.18*bell(x/16,(y+65.28)/3.91);
  const lips=1.72*bell(x/14.6,(y+55.7)/6.68)-.63*bell(x/13.1,(y+56.8)/1.21);
  return base+(socket+cheek+bridge+tip+chin+lips)*smooth(.983,.73,tx);
}
export const depth=(x,y)=>facialPlane(x,y,section(y));

function headSurface(parent){
  const skin=complexion(true,true);
  const rows=[[-81.8,0],[-80.8,.053],[-69.4,.17],[-45,.34],[-26,.54],[5,.71],[63,.86],[114.07,1]];
  const height=rows.map(([y,t])=>[t,y]);
  const nx=202,ny=144;
  // Allocate extra edges over the nose tip and at the chin.
  const coords=[];
  for(let j=0;j<=ny;j++){
    const y=profile(height,j/ny,1),row=section(y),[radius,front,side,back]=row;
    for(let i=0;i<=nx;i++) {
      const t=(i/nx-.5)*TAU;
      const theta=t-.51*Math.sin(t);
      const x=radius*Math.sin(theta),c=Math.cos(theta);
      const z=c>=0?facialPlane(x,y,row):side+(side-back)*c;
      coords.push([x,y,z]);
    }
  }
  const cream=color("#ffe9e0"),cheek=color("#ff948d"),shadow=color("#e99c92");
  const actor=patch(parent,"Mio · face",skin,nx,ny,(u,v,i,j)=>coords[j*(nx+1)+i],(u,v)=>{
    const [x,y,z]=coords[Math.round(v*ny)*(nx+1)+Math.round(u*nx)],a=Math.abs(x);
    const face=smooth(18,62,z), heat=bell((a-40)/18.66,(y+24.8)/9.64);
    return cream.clone().lerp(cheek,face*(.322*heat+.091*bell(a/10,(y+35)/8)))
      .lerp(shadow,.146*face*bell((a-37)/25,(y-1)/10)+.55*smooth(44,-9,z));
  });
  const pos=actor.geometry.attributes.position;
  const base=pos.array.slice(),influence=[];
  for(let k=0;k<pos.count;k++){
    const x=pos.getX(k),y=pos.getY(k),z=pos.getZ(k);
    const w=smooth(-51,-73,y)*smooth(7,54,z)*smooth(56,23,Math.abs(x));
    if(w)influence.push([k,w]);
  }
  let previous=-1;
  return e=>{
    skin.setHeat(e.blush);
    if(Math.abs(previous-e.open)<.0003)return;
    previous=e.open;
    for(const [i,w] of influence){
      pos.setY(i,base[3*i+1]-4.81*w*e.open);
      pos.setZ(i,base[3*i+2]-1.16*w*e.open);
    }
    pos.needsUpdate=true;
    actor.geometry.computeVertexNormals();
  };
}

// One uninterrupted strip runs under the choker. The lower ring remains
// locked to the torso, the upper part follows the animated skull.
function throat(parent) {
  const section=[[-124,32.4,37.5,-14],[-112,30.9,36.7,-14],
    [-94,26.7,31.9,-14],[-72,26.61,32.7,-13],[-56,29.91,36.2,-12],[-31,38,40.3,-12]];
  const neck=patch(parent,"Neck",ink("#ffffff",{vertexColors:true}),72,39,(u,v)=>{
    const t=(u-.5)*TAU,y=mix(-124,-31,v);
    return [profile(section,y,1)*Math.sin(t),y,profile(section,y,3)+profile(section,y,2)*Math.cos(t)];
  },(u,v)=>color("#ffdfcf").lerp(color("#d88f92"),.68*smooth(.258,.37,v)+.24*smooth(.34,.6,v)));
  neck.scale.setScalar(1/parent.scale.x);
  const pos=neck.geometry.attributes.position,rest=pos.array.slice();
  const weights=Float32Array.from({length:pos.count},(_,i)=>smooth(-62,-110,pos.getY(i)));
  neck.userData.neckSkin=weights;
  const last=new T.Quaternion(),inv=new T.Quaternion(),pt=V(),pivot=V(0,-111,-8);
  return bake=>{
    if(bake)inv.identity();else inv.copy(parent.parent.quaternion).invert();
    if(last.angleTo(inv)<.0001)return;
    last.copy(inv);
    for(let i=0;i<weights.length;i++) {
      pt.fromArray(rest,i*3).sub(pivot).applyQuaternion(inv).add(pivot);
      const w=weights[i];
      pos.setXYZ(i,mix(rest[3*i],pt.x,w),mix(rest[3*i+1],pt.y,w),mix(rest[3*i+2],pt.z,w));
    }
    pos.needsUpdate=true;neck.geometry.computeVertexNormals();
  };
}
export function mouth(parent,faceDepth=depth) {
  const lips=group(parent,"Lips");
  const make=(name,c,n=36,rows=3)=>patch(lips,name,ink(c),n,rows,()=>[0,0,0]);
  const dark=make("Lip line","#732738",44);
  const oral=make("Mouth","#812e42",42,8);
  const tongue=make("Tongue","#f88089",36,5),tooth=make("Smile","#fffbec",38,4);
  const blush=make("Lip colour","#ffaea8",36,3);
  const light=make("Lip glint","#fffdfa",24);
  lips.traverse(n=>n.frustumCulled=false);
  let a=-1,b=-1,c=-1;
  return e=>{
    const smile=clamp(e.smile-.13,-1,1),open=clamp(e.open),round=e.round*open;
    if(Math.abs(a-smile)+Math.abs(b-open)+Math.abs(c-round)<.0008)return;
    a=smile;b=open;c=round;
    const span=12.07+3.67*smile+.88*open-6.38*round;
    const point=(u,v,h=0,layer=0)=>{
      const q=u*2-1,x=span*q, d=1.-q*q;
      const level=-56.33+(.76+3.27*smile)*q*q+.2*q+.23*Math.cos(3*q);
      const width=Math.max(0,d);
      const y=level+open*(Math.pow(width,.81)*2.29-v*width**.626*(12.7+2.4*round))+h;
      return [x,y,faceDepth(x,y)+.55+layer];
    };
    oral.reshape((u,v)=>point(u,v),false);
    tongue.reshape((u,v)=>point(.1+.8*u,1.-.46*v*Math.sin(pi*u)**.68,0,.176),false);
    tooth.reshape((u,v)=>point(.071+.858*u,v*Math.sin(pi*u)**.6*(1.-round)*.235,0,.317),false);
    dark.reshape((u,v)=>point(u,0,(v-.51)*(.31+.74*Math.sin(pi*u)**.57+.49*u**6),.51),false);
    blush.reshape((u,v)=>point(.06+.88*u,1,(-.41-v*(1.78+.68*open))*Math.sin(pi*u),.14),false);
    light.reshape((u,v)=>point(.349+.157*u,1,-1.76-.58*open-.92*v*Math.sin(pi*u),.433),false);
  };
}
function nose(parent) {
  const mark=(name,c,x,y,w,h,a)=>{
    patch(parent,name,ink(c),14,3,(u,v)=>{
      const sign=v-.5;
      const px=x+w*sign*Math.sin(pi*u)+a*(u-.5);
      const py=y+h*(u-.5);
      return [px,py,depth(px,py)+.328];
    });
  };
  mark("Nose tip","#d97873",.21,-38.17,.73,2.64,-.39);
  mark("Nose glint","#fffdf9",-1.62,-33.96,2.01,6.68,.39);
  for(const s of [-1,1]){
    mark("Cheek light","#fff7f4",s*36.1,-21.2,3.5,1.24,-.05);
    mark("Cheek point","#fff7f4",s*39.1,-21.03,1.05,.91,0.);
  }
}
export async function face(head) {
  const model=headSurface(head),neck=throat(head),lip=mouth(head),frames=eyeglasses(head);
  nose(head);
  const [right,left]=await Promise.all([makeEye(head,-1,{depth}),makeEye(head,1,{depth})]);
  return (e,look,glasses,lift,style,time)=>{
    frames(glasses,lift,style.eyewear,style,time);
    neck(style.exportMorph);model(e);lip(e);
    right(look,Math.max(look.blink,e.blinkR),e);
    left(look,Math.max(look.blink,e.blinkL),e);
  };
}
