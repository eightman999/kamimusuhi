import {T,V,group,mesh} from "./mesh.js";
import {array,complexion,sculptedGeometry} from "./skin.js";
import {fitShoulders} from "./fit.js";
import collar from "./collar.json";

// Rest space is torso-local. The clavicles stay attached to the throat.
// Turning the arm from the vertical (without the cuff's extra roll) keeps
// the deltopectoral groove facing forward when she adjusts her glasses.
export function shoulders(torso,cloth) {
  const geo=sculptedGeometry(collar,100),skin=mesh(torso,"Shoulder girdle",geo,complexion(true));
  fitShoulders(geo);
  const skinMat=skin.material;
  geo.addEventListener("dispose",()=>{
    if(skin.material!==skinMat)skinMat.dispose();
  });
  const p=geo.attributes.position,base=p.array.slice();
  const weights=Float32Array.from(array(collar.weight,Uint8Array),w=>w/255);
  const side=Uint8Array.from(weights,(_,i)=>+(p.getX(i)>0));
  const deltoids=["r","l"].map(name=>group(torso,"Deltoid "+name));
  skin.userData.shoulderSkin={side,weights,deltoids};
  const rotation=[new T.Quaternion(),new T.Quaternion()];
  const down=V(0,-1,0),tmp=V(),local=V();
  const prev=[V(0,0,0),V(0,0,0)];
  return (arms,style)=>{
    skin.material=style.outfit==='casual'||style.outfit==='gothic'?cloth:skinMat;
    if(arms.every((a,i)=>a.elbow.distanceToSquared(prev[i])<.0001))return;
    for(let i=0;i<2;i++){
      prev[i].copy(arms[i].elbow);
      const axis=tmp.subVectors(arms[i].elbow,arms[i].shoulder).normalize();
      rotation[i].setFromUnitVectors(down,axis);
      deltoids[i].position.copy(arms[i].shoulder);
      deltoids[i].quaternion.copy(rotation[i]);
    }
    for(let i=0;i<p.count;i++){
      const w=weights[i];
      if(!w)continue;
      const s=side[i],joint=arms[s].shoulder;
      tmp.fromArray(base,3*i);
      local.subVectors(tmp,joint).applyQuaternion(rotation[s]).add(joint);
      local.lerp(tmp,1-w);
      // Compensate for volume lost in the middle of the skinning blend.
      local.x+=(2*s-1)*5.11*w*(1-w)*(1-rotation[s].w);
      p.setXYZ(i,local.x,local.y,local.z);
    }
    p.needsUpdate=true;
    geo.computeVertexNormals();
  };
}
