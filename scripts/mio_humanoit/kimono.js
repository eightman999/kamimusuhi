import {T,TAU,group,mix,clamp,smooth,bell,profile,ring,patch,shell,thread,metal,color,oval} from "./mesh.js";
import {cabochon,loop} from "./jewelry.js";
import {kumihimo,textile} from "./textiles.js";
import {complexion} from "./skin.js";

const pi=Math.PI;
export const cut=[
  [-389,86,69,1],[-352,93,76,2],[-333,98,83,4],[-318,103,89,7],
  [-295,111,98,9],[-267,115,103,11],[-238,116,96,9],[-207,116,81,6],
  [-185,129,73,1],[-165,130,62,-4],[-155,130,56,-7],[-148,128,49.7,-10],
  [-144,94,41,-11],[-136,56,39,-12],[-126,39,38,-14],[-115,34,39,-14],[-107,33,39,-14]
];
const width=y=>profile(cut,y,1);
const widthAt=(x,y)=>Math.sqrt(Math.max(0,1-(x/width(y))**2));

// Gentle curved tension lines from the obi, side seams and dart. The
// garment is a closed wrap, including under the crossing collar.
function folds(x,y) {
  const xs=Math.abs(x),d=y+336;
  const crease=xs-.61*d-.0011*d*d+2*Math.sin(.044*d+x*.013)+.028*x;
  const puckers=1.35*Math.sin(.352*crease)+1.29*Math.sin(.215*crease+1.29)
    +.58*Math.cos(.594*crease+.84);
  const compression=smooth(0,14,d)*smooth(102,4,d);
  const underarm=bell((xs-88)/28,(y+231)/39);
  const lift=4.26*bell((xs-55)/41,(y+268)/42);
  const lapel=smooth(16,49,Math.abs(x-(y+206)*.513-21));
  return lift+puckers*compression*2.12*(.11+.89*lapel)+
    (1.9*Math.sin(.206*(y+xs*.58))+.69*Math.sin(.397*y+.126*xs))*underarm+
    1.18*Math.sin(.18*(x+d*.348))*bell((xs-77)/28,(y+168)/28);
}
export function fitted(x,y,back=false){
  const v=widthAt(x,y);
  const depth=profile(cut,y,2);
  const extra=back?1.5*Math.sin(x*.23+.034*y)*smooth(-161,-321,y):folds(x,y);
  const upper=smooth(-218,-151,y);
  const narrow=smooth(26,93,Math.abs(x));
  const waist=smooth(-238,-193,y);
  const delta=back?
    waist*(.84*narrow-2.8*bell((y+165)/29)):
    -waist*(5.27+4.17*upper + narrow*(3.77+4.98*upper))+
      3.88*narrow*bell((y+209)/12)+6.21*narrow*bell((y+148)/13);
  return profile(cut,y,3)+(back?-1:1)*(depth+extra)*v+delta*smooth(.34,.65,v);
}

function neckline(parent,f) {
  const choker=group(parent,"Choker trim",0,8,0);
  const laces=[[-128,37.9,42.27,-14],[-122,34.9,40.8,-14],[-115,33.63,39.44,-14],[-113,33.01,39.1,-14]];
  const turn=(u,v,r=0)=>{
    const y=mix(-127,-113,v),a=(u-.5)*TAU,shape=1.6*(1-Math.cos(a));
    const [x,h,z]=ring(laces,u,y);
    return [x+r*Math.sin(a),h+shape,z+r*Math.cos(a)];
  };
  patch(choker,"Black velvet",f.trim,70,9,(u,v)=>turn(u,v));
  for(const v of [.075,.946]){
    patch(choker,"Selvedge",f.silver,70,2,(u,t)=>turn(u,v+.021*t,.18));
  }
  cabochon(choker,"Choker clasp",[0,-120,29.7],[5.05,5.26,3.26]);
  const link=loop(choker,"Chain",2.86,.667,f.silver,18);
  link.position.set(0,-127.6,31.2);link.rotation.x=-.51;
  const pendant=cabochon(choker,"Tear pendant",[0,-138.1,33.91],[5.24,8.3,3.13],true);
  pendant.rotation.x=-.11;
  return choker;
}

const neckEdge=(y,isBack)=>isBack?.3*Math.max(0,y+148):.513*Math.max(0,y+206);
const outer=y=>pi*.5-.774*smooth(-246,-174,y)+.008*smooth(-174,-148,y);

// C1 connection at the front and rear shoulder seams. The two ends
// use the existing garment's tangents, even for the narrow bound edges.
function roll(t,before,after) {
  if(t<=-1)return before(t);
  if(t>=1)return after(t);
  const a=before(-1),b=after(1),c=before(-.98),d=after(.98);
  const u=.5*(t+1),v=1-u;
  return a.map((p,i)=>mix(p,b[i],u*u*(3-2*u))+
    100*u*v*((c[i]-p)*v+(d[i]-b[i])*u));
}
function shoulder(parent,f,s) {
  const top=-148, bottom=-349;
  const sideCut=(u,y,back)=>{
    const a=mix(Math.asin(clamp(neckEdge(y,back)/width(y))),outer(y),u);
    const x=s*width(y)*Math.sin(a),z=fitted(x,y,back);
    return [x,y,z];
  };
  const over=(u,v)=>{
    const [a,,c]=sideCut(u,top,false),[b,,d]=sideCut(u,top,true);
    const arch=Math.sin(pi*v);
    const t=(1-Math.cos(pi*v))*.5;
    const support=1.-u;
    const x=mix(a,b,t)+s*(22.97*support*arch+1.32*u*arch);
    const height=8.79+17.75*support+1.22*Math.cos(5.67*u);
    return [x,top+height*arch,mix(c,d,t)-1.15*arch];
  };
  const rise=u=>11.6-.7*u, span=u=>.147+.049*u;
  const join=(u,t,back)=>roll(t,k=>sideCut(u,top+k*rise(u),back),k=>over(u,back?1-k*span(u):k*span(u)));
  const upper=(u,v)=>join(u,(v>.5?1-v:v)/span(u),v>.5);
  const side=(u,y,back)=>join(u,(y-top)/rise(u),back);
  const topStitch=(u,v)=>{
    const [x,y,z]=upper(u,v);
    return [x+s*.67,y+.78*Math.sin(pi*v),z+.93*Math.cos(pi*v)];
  };
  // Fold the armhole facing back against the deltoid. Drive both rims
  // from the same stations so there is no open edge above the armpit.
  const lining=(point,v,back)=>{
    const [x,y,z]=point;
    return [x-s*3.7*v,y-2.46*v,z+(back?1:-1)*19.3*v];
  };
  for(const back of [false,true]) {
    const topSide=(u,v)=>side(u,mix(bottom,top,v),back);
    patch(parent,back?"Back silk":"Wrapped silk",f.base,68,83,topSide);
    patch(parent,"Armhole lining",f.base,5,40,(u,v)=>{
      const y=mix(-235,top,v);
      return lining(side(1,y,back),u*smooth(-235,-216,y),back);
    });
    patch(parent,"Armhole facing",f.pearl,7,36,(u,v)=>{
      const y=mix(-235,top,v),t=.094*smooth(-233,-194,y);
      const [x,,z]=side(1-u*t,y,back);
      return [x+s*.67,y,z+(back?-1:1)*.93];
    });
    const points=Array.from({length:22},(_,i)=>{
      const v=i/21,y=mix(-233,top,v);
      const [x,,z]=side(1,y,back);
      return [x+s*.63,y,z+(back?-1:1)*.72];
    });
    thread(parent,"Rolled armhole",f.pearl,points,1.17,38);
    if(!back) {
      for(const a of [.744,.771]) {
        const seam=Array.from({length:28},(_,i)=>{
          const y=-333+149*i/27,[x,,z]=side(a-.17*smooth(-267,-181,y),y,false);
          return [x,y,z+.18];
        });
        thread(parent,"Blind stitch",f.stitch,seam,.23,42,4);
      }
    }
  }
  patch(parent,"Shoulder yoke",f.base,68,36,upper);
  patch(parent,"Yoke lining",f.base,6,28,(u,v)=>{
    const [x,y,z]=upper(1,v);
    return [x-s*4*u,y-u*(2.46+10.23*Math.sin(pi*v)),z-u*19.3*Math.cos(pi*v)];
  });
  patch(parent,"Shoulder facing",f.pearl,7,24,(u,v)=>topStitch(.906+.094*u,v));
  thread(parent,"Shoulder piping",f.pearl,Array.from({length:13},(_,j)=>topStitch(1,j/12)),1,24);
  return upper;
}

function collar(parent,f,s,upper) {
  const inner=s<0;
  const bottom=u=>inner?-220-45*u:-344;
  const offset=inner?3.2:8.54;
  const flat=(u,y,dz=0)=>{
    const x=s*((y+206)*.513+46*u);
    const raise=offset*(1-.43*smooth(-192,-148,y))+dz+1.72*Math.sin(pi*u)+.897*Math.cos(u*1.64*pi);
    const z=fitted(x,y)+raise*widthAt(x,y)*smooth(-344,-309,y);
    return [x,y,z];
  };
  const turn=(u,t,dz)=>roll(t,k=>flat(u,-148+14*k,dz),k=>across(u,.188*k,dz));
  const point=(u,y,dz=0)=>turn(u,(y+148)/14,dz);
  const wrap=(u,v,dz=0)=>turn(u,v/.188,dz);
  function edge(a,b,mat,z,n) {
    patch(parent,"Folded lapel",mat,n,92,(u,v)=>point(mix(a,b,u),mix(bottom(mix(a,b,u)),-148,v),z));
  }
  // Set the outer rolled edge back into the bodice, including at the obi.
  patch(parent,"Return of lapel",f.base,6,82,(u,v)=>{
    const y=mix(bottom(1),-148,v);
    const [x,,z]=point(1,y,.15);
    return [x+s*1.3*Math.sin(u*pi),y,z-u*(offset+4)];
  });
  edge(.012,1,f.base,0,22);
  edge(.823,1.041,f.pearl,.41,5);
  edge(.035,.761,f.base,1.06,18);
  edge(-.044,.052,f.silk,1.31,5);
  for(const [u,r,m] of [[-.033,.73,f.silk],[.021,.68,f.silk],[.782,.72,f.stitch],[.839,.84,f.pearl],[1,.916,f.pearl]]) {
    const line=Array.from({length:45},(_,i)=>point(u,mix(bottom(u),-148,i/44),1.19));
    thread(parent,"Bound edge",m,line,r,70);
  }

  // The lapel turns over the same yoke, then runs along the nape.
  // At the shoulder seam it is a continuation of the exact front cut.
  function across(u,v,dz){
    const q=u*.694*(1-.21*v);
    const a=upper(q,v),b=upper(q,0),c=flat(u,-148,dz);
    const weight=1-smooth(0,.36,v), t=pi*v;
    const loft=(1-weight)*(2.3+1.28*Math.sin(pi*u)+dz);
    return [a[0]+weight*(c[0]-b[0]),a[1]+loft*Math.sin(t),
      a[2]+weight*(c[2]-b[2])+loft*Math.cos(t)];
  };
  patch(parent,"Eri",f.base,28,54,(u,v)=>wrap(u,v));
  patch(parent,"Scarlet binding",f.silk,7,54,(u,v)=>wrap(mix(-.046,.054,u),v,1.31));
  patch(parent,"Collar turn",f.pearl,7,54,(u,v)=>wrap(.824+.216*u,v,.43));
  for(const [u,r,mat] of [[-.023,1.17,f.silk],[.029,.73,f.silk],[.802,.83,f.stitch],[1,.88,f.pearl]]){
    const path=Array.from({length:39},(_,k)=>wrap(u,k/38,1.09));
    thread(parent,"Bound collar",mat,path,r,56);
  }
}

export function upperBody(body,f){
  const choker=neckline(body,f);
  const lapels=group(body,"Kimono collar");
  for(const s of [-1,1]){
    const upper=shoulder(body,f,s);collar(lapels,f,s,upper);
  }
  return {choker,lapels};
}
