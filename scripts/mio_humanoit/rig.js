// A metre-scale export rig. The interactive stage solves wrists in torso space.
// For interchange, derive LOCAL rotations from the world-space FK/IK solution.
import {T, V, clamp, smooth} from "./mesh.js";
const metre = new T.Matrix4().makeScale(.001,.001,.001).setPosition(0,1.486,0);

export function captureRig(character) {
  const {root,body,head}=character;
  const bones=[], entries=[], positions=[], rotations=[], owners=new Map(), byName=new Map();
  function add(name,parent,source,offset=[0,0,0]) {
    if(!source||byName.has(name))throw Error("Invalid source for "+name);
    const bone=new T.Bone();
    bone.name=name;
    const index=bones.length;
    if(parent!==null)bones[parent].add(bone);
    bones.push(bone);
    entries.push({source,offset:V(...offset),parent});
    owners.set(source,index);byName.set(name,index);
    positions.push([]);rotations.push([]);
    return index;
  }
  const top=add("root",null,root,[0,-1486,0]);
  const pelvis=add("pelvis",top,body,[0,-647,-6]);
  const low=add("spine_01",pelvis,body,[0,-482,-5]);
  const mid=add("spine_03",low,body,[0,-341,-5]);
  const chest=add("spine_05",mid,body,[0,-212,-5]);
  const neck=add("neck_01",chest,head.parent);
  const skull=add("head",neck,head);
  owners.set(body,chest);
  add("hakama",pelvis,body.getObjectByName("Pleated hakama"),[0,-580,0]);
  add("glasses",skull,head.getObjectByName("Glasses"),[0,-11,87]);
  for(const [side,s] of [["r",-1],["l",1]]){
    const leg=body.getObjectByName("Leg "+side.toUpperCase());
    const thigh=add("thigh_"+side,pelvis,leg);
    const knee=add("calf_"+side,thigh,leg,[0,-376,13]);
    add("foot_"+side,knee,leg,[0,-723,-8]);
    owners.set(leg,thigh);
    const arm=body.getObjectByName("Arm "+side);
    const clavicle=add("clavicle_"+side,chest,arm,[s*57,-166,0]);
    const upper=add("upperarm_"+side,clavicle,arm.getObjectByName("Upper arm"));
    const lower=add("lowerarm_"+side,upper,arm.getObjectByName("Forearm"));
    const palm=add("hand_"+side,lower,arm.getObjectByName("hand_"+side));
    add("carpus_"+side,palm,arm.getObjectByName("Wrist pivot"));
    add("deltoid_"+side,clavicle,body.getObjectByName("Deltoid "+side));
    for(const [row,node] of arm.getObjectByName("Kimono sleeve").userData.sleeveSkin.bends)
      add("elbow_fabric_"+row+"_"+side,upper,node);
    const sleeve=add("sleeve_"+side,lower,arm.getObjectByName("Trailing sleeve"));
    add("fringe_"+side,sleeve,arm.getObjectByName("Fringe"));
    add("ear_"+side,skull,head.getObjectByName((s>0?"Left":"Right")+" fox ear"));
    const names=["index","middle","ring","pinky","thumb"];
    names.forEach((digit,i)=>{
      let parent=palm;
      for(let j=0;j<3;j++)parent=add(digit+"_0"+(j+1)+"_"+side,parent,arm.getObjectByName("Phalanx "+i+j));
    });
  }
  let pendant=0;
  head.traverse(node=>{
    if(["Kanzashi","Pendulum"].includes(node.name))add("pendant_"+(++pendant),skull,node);
  });

  // The interactive groom transports every ring along a simulated
  // guide. Sample the five front locks on either side so the raised
  // cuff still moves the hair in a portable skeletal animation.
  const strands=new Map(), guides=[];
  head.traverse(node=>{
    if(node.userData.sweepStart===undefined)return;
    const [cols,rows]=node.userData.grid;
    const links=[{row:0,id:skull}];
    for(const t of [.385,.56,.71,.857,1]){
      const row=Math.round(rows*t), id=add("tress_"+guides.length,skull,node);
      guides.push({offset:entries[id].offset,p:node.geometry.attributes.position,k:row*(cols+1)});
      links.push({row,id});
    }
    for(let j=0;j<=rows;j++){
      const k=links.findIndex(link=>link.row>=j&&link.row>0);
      const a=links[k-1],b=links[k];
      strands.set(node.userData.sweepStart+3*j,[a.id,b.id,(j-a.row)/(b.row-a.row)]);
    }
  });
  const world=entries.map(()=>new T.Matrix4());
  const sourceWorld=new T.Matrix4(), frame=new T.Matrix4(), scale=V(1,1,1), unity=V(1,1,1);
  function solve(){
    root.updateMatrixWorld(true);
    for(const {offset,p,k} of guides)offset.fromBufferAttribute(p,k);
    for(let i=0;i<entries.length;i++){
      const {source,offset,parent}=entries[i], bone=bones[i];
      sourceWorld.multiplyMatrices(metre,source.matrixWorld);
      sourceWorld.decompose(bone.position,bone.quaternion,scale);
      // The left palm is locally mirrored. The bind vertices include that
      // mirror, so skeletal transforms must contain only proper rotations.
      bone.position.copy(offset).applyMatrix4(sourceWorld);
      world[i].compose(bone.position,bone.quaternion.normalize(),unity);
      if(parent!==null){
        frame.copy(world[parent]).invert().multiply(world[i]);
        frame.decompose(bone.position,bone.quaternion,scale);
        bone.quaternion.normalize();
      }
    }
    bones[0].updateMatrixWorld(true);
  }

  function record(){
    solve();
    for(let i=0;i<bones.length;i++){
      positions[i].push(bones[i].position.clone());
      const q=bones[i].quaternion.clone();
      if(rotations[i].length && q.dot(rotations[i].at(-1))<0)q.set(-q.x,-q.y,-q.z,-q.w);
      rotations[i].push(q);
    }
  }

  function tracks(times){
    const list=[];
    for(let i=0;i<bones.length;i++){
      for(const [samples,name,Track] of [[positions[i],"position",T.VectorKeyframeTrack],
                                          [rotations[i],"quaternion",T.QuaternionKeyframeTrack]]){
        for(let k=1;k<times.length;k++){
          const t=smooth(times.at(-1)-.68,times.at(-1),times[k]);
          if(t>0){
            if(name==="position")samples[k].lerp(samples[0],t);
            else samples[k].slerp(samples[0],t).normalize();
          }
        }
        const data=samples.flatMap(v=>v.toArray());
        const base=bones[i][name].toArray();
        if(data.some((v,k)=>Math.abs(v-base[k%base.length])>1e-6)) {
          list.push(new Track(bones[i].name+"."+name,times,data).optimize());
        }
        samples.length=0;
      }
    }
    return list;
  }

  function skin(node,geo){
    let parent=node.parent;
    while(parent&&!owners.has(parent))parent=parent.parent;
    if(!parent)throw Error("Unbound mesh: "+node.name);
    const index=owners.get(parent), n=geo.attributes.position.count;
    const js=new Uint16Array(n*4),ws=new Float32Array(n*4);
    const sleeve=node.userData.sleeveSkin;
    if(sleeve){
      const joints=[sleeve.shoulder,...sleeve.bends.map(([,link])=>link),sleeve.forearm].map(x=>owners.get(x));
      for(let i=0;i<n;i++){
        const t=clamp((Math.floor(i/sleeve.stride)-8)/4,0,joints.length-1);
        const a=Math.min(joints.length-2,Math.floor(t)), w=t-a;
        js[i*4]=joints[a];js[i*4+1]=joints[a+1];
        ws[i*4]=1-w;ws[i*4+1]=w;
      }
      geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
      geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
      return;
    }
    if(node.geometry.attributes.hairAxis||node.name==="Loose silver fibres"){
      const p=node.geometry.attributes.position;
      for(let i=0;i<n;i++){
        const {strandGuide,sweepStart,grid}=node.userData;
        const slot=strandGuide?strandGuide[i>>1]:sweepStart+3*Math.floor(i/(grid[0]+1));
        const link=strands.get(slot);
        if(link){
          const [a,b,t]=link;
          js[4*i]=a;js[4*i+1]=b;ws[4*i]=1-t;ws[4*i+1]=t;
          continue;
        }
        const w=.81*smooth(-45,-174,p.getY(i));
        js[i*4]=skull;js[i*4+1]=chest;
        ws[i*4]=1-w;ws[i*4+1]=w;
      }
      geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
      geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
      return;
    }
    const neckSkin=node.userData.neckSkin;
    if(neckSkin){
      for(let i=0;i<n;i++){
        js[i*4]=skull;js[i*4+1]=chest;
        ws[i*4]=1-neckSkin[i];ws[i*4+1]=neckSkin[i];
      }
      geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
      geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
      return;
    }
    const shoulder=node.userData.shoulderSkin;
    if(shoulder){
      for(let i=0;i<n;i++){
        js[i*4]=chest;
        js[i*4+1]=owners.get(shoulder.deltoids[shoulder.side[i]]);
        ws[i*4]=1-shoulder.weights[i];ws[i*4+1]=shoulder.weights[i];
      }
      geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
      geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
      return;
    }
    const hand=node.userData.digitSkin;
    if(hand){
      const remap=hand.links.map(link=>owners.get(link));
      if(remap.some(id=>id===undefined))throw Error("Missing hand joint");
      js.set(Uint16Array.from(hand.ids,i=>remap[i]));
      ws.set(hand.weights);
      for(let i=0;i<n;i++){
        const w=hand.wristMix[i];
        if(!w)continue;
        const k=i*4;
        js[k]=remap[0];js[k+1]=owners.get(hand.carpus);
        ws[k]=1-w;ws[k+1]=w;ws[k+2]=ws[k+3]=0;
      }
      geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
      geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
      return;
    }
    const leg=parent.name.startsWith("Leg ");
    const side=leg?parent.name.at(-1).toLowerCase():"";
    for(let k=0;k<n;k++){
      const y=geo.attributes.position.getY(k);
      let first=index, second=index, blend=0;
      if(leg){
        first=byName.get("foot_"+side);
        second=byName.get("calf_"+side);
        if(node.name==="Tights"){
          first=second;second=byName.get("thigh_"+side);
          blend=smooth(.342,.465,y);
        }
      }else if(index===chest){
        const levels=[[pelvis,.831],[low,.996],[mid,1.137],[chest,1.266]];
        first=pelvis;
        for(const [joint,h] of levels){
          if(y>=h){first=joint;continue;}
          const at=levels.find(row=>row[0]===first)[1];
          second=joint;
          blend=at===h?0:clamp((y-at)/(h-at));
          break;
        }
      }
      js[k*4]=first;js[k*4+1]=blend?second:0;
      ws[k*4]=1-blend;ws[k*4+1]=blend;
    }
    geo.setAttribute("skinIndex",new T.Uint16BufferAttribute(js,4));
    geo.setAttribute("skinWeight",new T.Float32BufferAttribute(ws,4));
  }
  solve();
  const skeleton=new T.Skeleton(bones);
  return {skeleton,root:bones[0],solve,record,tracks,skin,metre};
}
