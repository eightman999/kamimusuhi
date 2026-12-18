import {T,V,xyz,group,mesh,mix,clamp,smooth,patch,satin} from "./mesh.js";
import {array,sculptedGeometry,complexion} from "./skin.js";
import data from "./digits.json";

function nail(last,a,b,i,mat) {
  const length=b.clone().sub(a),d=length.clone().normalize();
  const normal=(i===4?V(.78,-.26,-.67):V(0,0,-1));
  normal.addScaledVector(d,-normal.dot(d)).normalize();
  const side=d.clone().cross(normal).normalize();
  const width=[3.46,3.66,3.44,2.58,3.61][i];
  const h=[4.64,4.93,4.52,3.86,4.54][i];
  patch(last,"Nail",mat,12,10,(u,v)=>{
    const x=2*u-1, t=mix(.26+.083*x*x,.792-.094*x*x,v);
    return length.clone().multiplyScalar(t).addScaledVector(side,x*width)
      .addScaledVector(normal,h*(1-.29*x*x-.079*(2*v-1)**2-.17*v**4)).toArray();
  });
}

// The connected skin and GLB share exactly the same four normalized
// influences per vertex. Joint matrices below are in palm-local space.
export function hand(parent,f,s) {
  const palm=group(parent,"hand_"+(s<0?"r":"l"));
  palm.scale.x=-s;
  const geo=sculptedGeometry(data), skin=mesh(palm,"Hand",geo,complexion(true));
  const p=geo.attributes.position,rest=p.array.slice();
  const ids=array(data.ids,Uint8Array);
  const weights=Float32Array.from(array(data.w,Uint16Array),v=>v/65535);
  for(let k=0;k<ids.length;k+=4){
    const sum=weights[k]+weights[k+1]+weights[k+2]+weights[k+3];
    for(let i=0;i<4;i++)weights[k+i]/=sum;
  }
  const links=[palm],matrices=[new T.Matrix4()];
  const nailMat=satin("#f8c7bf",{metalness:.04,roughness:.37});
  const fingers=data.joints.map((points,i)=>{
    let current=palm;
    const path=points.map(xyz);
    const joints=path.slice(0,3).map((point,j)=>{
      const offset=j?point.clone().sub(path[j-1]):point;
      const bone=group(current,"Phalanx "+i+j,...offset.toArray());
      current=bone;links.push(bone);
      const matrix=new T.Matrix4(),deform=new T.Matrix4();
      matrices.push(deform);
      return {bone,matrix,deform,inv:new T.Matrix4().makeTranslation(-point.x,-point.y,-point.z)};
    });
    if(i!==4)nail(current,path[2],path[3],i,nailMat);
    return joints;
  });
  // A palm and forearm can twist independently. Bake this helper as a
  // separate joint, otherwise the last ring of the hand follows the palm
  // through the bracelet when the wrist bends.
  const carpus=group(palm,"Wrist pivot");
  const wristMix=Float32Array.from({length:p.count},(_,i)=>smooth(9,-18,rest[i*3+1]));
  skin.userData.digitSkin={ids,weights,links,carpus,wristMix};
  return (pos,orientation,bend,spread,point,curl,elbow,hold)=>{
    palm.position.copy(pos);palm.quaternion.copy(orientation);
    fingers.forEach((joints,i)=>{
      let parent=matrices[0];
      joints.forEach(({bone,matrix,deform,inv},j)=>{
        const idle=i===4?0:(curl[i]?.[j]||0);
        const natural=clamp(idle*.7,-.05,.32)*(1-spread)+bend*[.54,.91,.61][j];
        const pointBend=i===0?[.032,-.089,-.097][j]:[.69,.91,.49][j];
        if(i===4){
          bone.rotation.set(.094+.19*bend+.132*hold,-.081-.159*bend-.09*hold,j===0?.13-.24*spread+.09*hold:0);
        }else{
          const fan=j===0?(i-1.57)*mix(-.093,.078,spread)+[.026,.039,.058,-.149][i]*hold:0;
          const rest=([.08,.175,.18,.188][i]+[-.07,.073,-.153][j])*(s<0?1:.85);
          bone.rotation.set(mix(mix(natural,pointBend,point),rest,hold),0,fan,"ZXY");
        }
        bone.updateMatrix();
        matrix.multiplyMatrices(parent,bone.matrix);
        deform.multiplyMatrices(matrix,inv);
        parent=matrix;
      });
    });
    // The attached wrist bridges the angle between palm and forearm.
    // Rotate the forearm end in palm space. Keep the carpus and fingers free.
    const local=elbow.clone().sub(pos).normalize().applyQuaternion(orientation.clone().invert());
    local.x*=-s;
    const bendWrist=new T.Quaternion().setFromUnitVectors(V(0,-1,0),local);
    carpus.quaternion.copy(bendWrist);
    const wrist=new T.Quaternion(),point3=V();
    for(let k=0,i=0;k<rest.length;k+=3,i+=4){
      const a=rest[k],b=rest[k+1],c=rest[k+2];
      let x=0,y=0,z=0;
      for(let j=i;j<i+4&&weights[j];j++){
        const m=matrices[ids[j]].elements,w=weights[j];
        x+=w*(a*m[0]+b*m[4]+c*m[8]+m[12]);
        y+=w*(a*m[1]+b*m[5]+c*m[9]+m[13]);
        z+=w*(a*m[2]+b*m[6]+c*m[10]+m[14]);
      }
      if(b<9){
        wrist.identity().slerp(bendWrist,wristMix[k/3]);
        point3.set(x,y,z).applyQuaternion(wrist);
        x=point3.x;y=point3.y;z=point3.z;
      }
      p.array[k]=x;p.array[k+1]=y;p.array[k+2]=z;
    }
    p.needsUpdate=true;geo.computeVertexNormals();
  };
}
