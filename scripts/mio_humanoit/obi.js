import {T,TAU,group,mix,clamp,smooth,bell,profile,ring,patch,shell,thread,metal,color,oval} from "./mesh.js";
import {kumihimo,textile} from "./textiles.js";

export const belt=[
  [-456,109,98,-2],[-434,106,94,0],[-416,101,92,0],[-391,95,88,1],
  [-358,98,89,2],[-331,102,93,4],[-326,102,94,4]
];
function point(a,t,r=0) {
  const y=mix(-424,-327,t),c=Math.cos(a);
  const low=14.3*Math.max(0,1-Math.abs(Math.sin(a))*1.11)*Math.max(0,1-t)**1.6;
  const [x,,z]=ring(belt,a/TAU+.5,y);
  return [x+r*Math.sin(a),y-low,z+c*r];
}
export function obi(body,f) {
  const band=group(body,"Obi");
  patch(band,"Layered obi",f.night,96,22,(u,v)=>point(TAU*(u-.5),v));
  function trim(t,d,r,m){
    patch(band,"Selvedge",m,94,4,(u,v)=>point(TAU*(u-.5),t+d*v,r+.39*Math.sin(Math.PI*v)));
  }
  trim(.01,.061,1.4,f.trim);
  trim(.035,.019,2.15,f.pearl);
  trim(.932,.068,1.91,f.silk);
  trim(.912,.025,1.63,f.trim);
  trim(.42,.161,2.3,f.trim);
  for(const [start,end] of [[-1.08,-.26],[-.37,.32],[.88,.247],[1.64,.91],[-2.21,-1.65],[2.67,1.87]]){
    for(const a of [-.003,.024]){
      const pts=Array.from({length:21},(_,i)=>point(mix(start,end,i/20)+a,mix(.07,.92,i/20),.91));
      thread(band,"Metallic inlay",f.silver,pts,a<0?1.14:.36,34);
    }
  }
  for(const t of [.476,.551]){
    const points=Array.from({length:57},(_,i)=>point((i/56-.5)*TAU,t,4));
    kumihimo(band,"Obijime",f.silk,points,2.76,15);
  }
  const knot=group(band,"Auspicious knot",0,-379,95);
  for(const s of [-1,1]) {
    const path=[[s*2,-9,3],[s*10,-9,5],[s*19,-4,6],[s*18,1,9],[s*8,6,8],[s*4,10,3],
      [s*10,11,2],[s*18,6,3],[s*19,-1,5],[s*10,-6,9],[s*3,-10,10],
      [-s*4,-8,7],[-s*10,-1,4],[-s*7,6,5],[0,8,7]];
    kumihimo(knot,"Decorative knot",f.silk,path,3.07,13);
  }
  kumihimo(knot,"Binding",f.silk,[[0,-6,4],[-4,-2,9],[-3,4,11],[0,6,7],[4,3,6],[4,-3,11],[0,-6,11]],3.51,17);
  return band;
}
