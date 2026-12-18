// UVs for the shader-baked GLB. Everything is generated from the
// original 3D surfaces. The eyes and front locks get extra texel density.
import {T,clamp,V} from "./mesh.js";
import {array} from "./skin.js";
import cornerData from "./corners.json";

const capacity=2048, gutter=4;
function requested(o) {
  const name=o.name;
  if(name==="Mio · face")return [562,385];
  if(name==="Hand")return [167,209];
  if(name==="Shoulder girdle")return [295,185];
  if(name==="Pleats")return [533,228];
  if(name.startsWith("Iris "))return [214,112];
  if(name==="Cut aquamarine")return [120,120];
  if(name==="Pinna")return [155,179];
  if(name==="Ear reverse")return [93,109];
  if(name==="Neck")return [149,57];
  if(name==="Back silk"||name==="Wrapped silk")return [150,224];
  if(name==="Kimono sleeve")return [180,184];
  if(name==="Furisode")return [172,194];
  if(name==="Tights")return [156,244];
  if(name==="Boots")return [184,151];
  if(name==="Silver lower rim")return [15,164];
  if(!o.userData.grid)return [24,24];
  const [cols,rows]=o.userData.grid;
  const p=o.geometry.attributes.position, v=V(),w=V();
  const point=(i,j)=>Math.round(j)*(cols+1)+Math.round(i);
  const dist=(i,j,x,y)=>v.fromBufferAttribute(p,point(i,j)).distanceTo(
    w.fromBufferAttribute(p,point(x,y)));
  let a=0,b=0;
  for(const t of [.2,.43,.71]){
    for(let i=0;i<cols;i++)a+=dist(i,t*rows,i+1,t*rows)/3;
    for(let j=0;j<rows;j++)b+=dist(t*cols,j,t*cols,j+1)/3;
  }
  const hair=!!o.geometry.attributes.hairAxis;
  if(hair){
    const fringe=b<240||o.userData.sweepStart!==undefined;
    return [clamp(a*(fringe?1.32:.6),16,85),clamp(b*(fringe?1.01:.49),96,281)];
  }
  return [clamp(a,12,192),clamp(b,12,156)];
}

function pack(charts, scale){
  const tiles=charts.map(o=>{
    const [w,h]=o.want.map(q=>Math.ceil(q*scale)+2*gutter);
    return {...o,w,h};
  });
  tiles.sort((a,b)=>b.h-a.h || b.w-a.w);
  const shelves=[];
  let end=0,used=0;
  for(const tile of tiles){
    let best=null;
    for(const shelf of shelves)if(shelf.x+tile.w<=capacity&&
        (!best||shelf.h<best.h))best=shelf;
    if(!best){
      if(end+tile.h>capacity||tile.w>capacity)return null;
      best={x:0,y:end,h:tile.h};
      shelves.push(best);
      end+=tile.h;
    }
    tile.x=best.x+gutter;tile.y=best.y+gutter;
    best.x+=tile.w;
    tile.w-=2*gutter;tile.h-=2*gutter;
    used+=tile.w*tile.h;
  }
  return {tiles,occupancy:used/capacity**2};
}

export function chartPlan(root) {
  const rows=[];
  root.traverseVisible(o=>{
    if(o.isMesh&&!o.material.transparent&&o.name!=="Silk filaments")rows.push({o,want:requested(o)});
  });
  let lo=.08,hi=3;
  for(let i=0;i<16;i++){
    const mid=(lo+hi)/2;
    if(pack(rows,mid))lo=mid;else hi=mid;
  }
  const plan=pack(rows,lo);
  if(!plan||plan.occupancy<.45)throw Error("UV allocation failed");
  return {...plan,gutter,capacity};
}

function splitUVs(geo,raw){
  const idx=geo.index.array,n=idx.length;
  if(raw.length!==n*2)throw Error("Incompatible seam layout");
  const index=[],sources=[],uv=[],table=new Map();
  for(let i=0;i<n;i++){
    const a=raw[2*i],b=raw[2*i+1],key=idx[i]*4294967296+a*65536+b;
    if(!table.has(key)){
      table.set(key,sources.length);
      sources.push(idx[i]);uv.push(a/65535,b/65535);
    }
    index.push(table.get(key));
  }
  // Split only the UV seams. Bone indices and normalized weights must follow
  // the original vertex. The hands and shoulder have no expression morphs.
  if(geo.morphAttributes.position)throw Error("Unmapped shape key on seam");
  for(const [attr,data] of Object.entries(geo.attributes)){
    const d=data.itemSize,out=new data.array.constructor(sources.length*d);
    for(let i=0;i<sources.length;i++)for(let k=0;k<d;k++)out[i*d+k]=data.array[sources[i]*d+k];
    geo.setAttribute(attr,new T.BufferAttribute(out,d,data.normalized));
  }
  geo.setIndex(index);
  return new T.Float32BufferAttribute(uv,2);
}

export function remap(o,geo,tile) {
  const p=geo.attributes.position;
  let local;
  if(Object.hasOwn(cornerData,o.name)){
    local=splitUVs(geo,array(cornerData[o.name],Uint16Array));
  }else if(o.userData.grid){
    const [nx,ny]=o.userData.grid;
    local=new T.BufferAttribute(new Float32Array(p.count*2),2);
    for(let i=0;i<p.count;i++)local.setXY(i,(i%(nx+1))/nx,Math.floor(i/(nx+1))/ny);
  }else if(!geo.index||o.name==="Cut aquamarine"||o.geometry.type==="OctahedronGeometry"){
    const n=Math.ceil(Math.sqrt(p.count/3));
    local=new T.BufferAttribute(new Float32Array(p.count*2),2);
    for(let i=0;i<p.count;i++){
      const k=Math.floor(i/3);
      local.setXY(i,(k%n+(i%3===1?.88:.12))/n,(Math.floor(k/n)+(i%3===2?.88:.12))/n);
    }
  }else local=geo.attributes.uv.clone();
  const at=local.clone();
  for(let i=0;i<at.count;i++)at.setXY(i,
    (tile.x+.5+clamp(local.getX(i))*(tile.w-1))/capacity,
    (tile.y+.5+clamp(local.getY(i))*(tile.h-1))/capacity);
  geo.setAttribute("uv",at);
  return local;
}
