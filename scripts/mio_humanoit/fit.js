import {V,smooth,mix} from "./mesh.js";

// The seam, the cut of all three outfits, and the articulated upper
// arms share one fitting in torso space (millimetres).
export const breadth=.835, depth=.927;
const drop=6.5;
export function pivot(s) {return V(s*124*breadth,-187-drop,-5*depth);}
export function fitShoulders(geo){
  const p=geo.attributes.position;
  for(let i=0;i<p.count;i++){
    const x=p.getX(i),y=p.getY(i),z=p.getZ(i);
    const t=smooth(29,91,Math.abs(x));
    const neck=smooth(-111,-145,y);
    p.setXYZ(i,x*mix(1,breadth,Math.max(t,neck)),y-drop*t,z*mix(1,depth,neck));
  }
  p.needsUpdate=true;
  geo.computeVertexNormals();
}
