import {T,V,TAU,group,patch,oval,thread,jewel,profile,ring,clamp,mix,smooth,bell,shell,color,satin,metal} from "./mesh.js";
import {tassel} from "./jewelry.js";
import {kumihimo,textile} from "./textiles.js";
import {complexion} from "./skin.js";

const pi=Math.PI;

// Loft one continuous piece of cloth over the elbow. The upper and lower
// rings follow the IK pivots. A rounded corner keeps the wide outer fold
// intact when the forearm is raised.
function bridge(parent,shoulder,forearm,f,up,lo) {
  const columns=82,rows=48,from=136,to=137,len=234-from+to;
  const base=[];
  for(let j=0;j<=rows;j++) {
    const d=from+len*j/rows,k=d-234, t=smooth(-55,56,k);
    const line=[];
    for(let i=0;i<=columns;i++){
      const u=i/columns,a=TAU*(u-.5);
      const A=up(u,Math.min(234,d)),B=lo(u,Math.max(0,k));
      const pleat=Math.sin(7*a+.0037*k+.23*Math.sin(k*.036))*.91+Math.sin(12*a-.004*k)*.42;
      const fullness=9*bell(k/72)+pleat*3.23*bell((k+10)/84);
      line.push([mix(A[0],B[0],t)+fullness*Math.sin(a),mix(A[1]-Math.min(234,d),B[1]-Math.max(0,k),t),
        mix(A[2],B[2],t)+fullness*Math.cos(a)]);
    }
    base.push({line,t,d,k});
  }
  const part=patch(parent,"Kimono sleeve",f.night,columns,rows,()=>[0,0,0]);
  // Carry the axial twist over several rings in interchange files.
  // One linear elbow blend can otherwise collapse the wide kimono sleeve.
  const bends=[12,16,20,24,28].map(j=>[j,group(parent,"Drape bend "+j)]);
  part.userData.sleeveSkin={shoulder,forearm,bends,stride:columns+1};
  part.frustumCulled=false;
  const p=part.geometry.attributes.position,q=new T.Quaternion(),v=V(),a=V(),b=V(),center=V();
  const yAxis=V(0,1,0);
  return ()=>{
    const ax=yAxis.clone().applyQuaternion(shoulder.quaternion),bx=yAxis.clone().applyQuaternion(forearm.quaternion);
    for(let j=0,k=0;j<=rows;j++){
      const row=base[j];
      a.copy(shoulder.position).addScaledVector(ax,row.d);
      b.copy(forearm.position).addScaledVector(bx,row.k);
      center.lerpVectors(a,b,row.t);
      q.copy(shoulder.quaternion).slerp(forearm.quaternion,row.t);
      for(const [station,link] of bends)if(j===station){
        link.position.copy(center);
        link.quaternion.copy(q);
      }
      for(let i=0;i<=columns;i++,k++){
        v.fromArray(row.line[i]).applyQuaternion(q).add(center);
        p.setXYZ(k,v.x,v.y,v.z);
      }
    }
    p.needsUpdate=true;
    part.geometry.computeVertexNormals();
  };
}
function aim(frame,base,end) {
  const y=end.clone().sub(base).normalize();
  const z=V(0,0,1);
  let x=V().crossVectors(y,z);
  if(x.lengthSq()<.0001)x=V(1,0,0);
  x.normalize();z.crossVectors(x,y).normalize();
  frame.position.copy(base);
  frame.quaternion.setFromRotationMatrix(new T.Matrix4().makeBasis(x,y,z));
}

const bellSleeve=[[44,39,40,0],[54,40,41,0],[71,41,43,0],[76,49,51,1],[84,51,51,1],
  [97,45,46,0],[112,43,43,0],[126,42,43,0],[144,46,47,0],[171,51,52,0],
  [205,55,54,-1],[233,54,54,-2],[253,40,41,-2]];
const outerCuff=[[-23,36,38,0],[-7,52,50,0],[17,54,54,0],[56,57,51,1],[87,55,49,0],
  [117,58,48,0],[143,61,48,1],[154,63,49,1],[165,65,50,2]];
const overlap=[[-335,46,32,-9],[-298,58,35,-9],[-212,71,39,-8],[-115,72,45,-2],
  [-68,69,49,0],[-22,60,49,0],[12,49,37,0],[43,16,16,0]];

function sleeveSurface(rows,upper,s) {
  return (u,y,r=0)=>{
    const a=TAU*(u-.5);
    const c=Math.cos(a),q=Math.sin(a);
    const gathering=upper?smooth(63,101,y):1-smooth(123,161,y);
    const peak=upper?bell((y-121)/30):.32;
    const ph=a*9+.56*Math.sin(a+y*.039)+s*.009*y;
    const creases=3.67*Math.cos(ph)+1.92*Math.cos(a*13-.01*y)+1.41*Math.sin(a*6+.01*y);
    const ridge=(1.34+.26*Math.cos(4*a))*Math.cos((y+7*Math.cos(a*3))*.15);
    const crisp=upper?1:.68;
    const d=r+gathering*(creases*crisp*(.98-.52*peak)+ridge*(.91+.57*peak))+
      (upper?0:2.42*Math.sin(3.*a+1.23)*smooth(84,157,y));
    const rise=(upper?7.3:9.46)*Math.cos(a+.67*s)+gathering*2.17*Math.sin(a*5);
    const taper=upper?1-smooth(82,172,y):0;
    return [(profile(rows,y,1)+d)*q*(1-.15*taper),y+rise,
      (profile(rows,y,2)+d)*c*(1-.077*taper)+profile(rows,y,3)];
  };
}
function piping(node,fn,y,h,r,mat) {
  patch(node,"Sleeve binding",mat,84,4,(u,v)=>fn(u,y+h*v,r+.39*Math.sin(pi*v)));
}

function knot(arm,f,s) {
  const bow=group(arm,"Sleeve knot",-s*18.6,126,39.9);
  // Local +y points away from the shoulder.
  bow.rotation.y=-s*.395;
  const silk=textile("#891a32","braid");
  for(const a of [-1,1]){
    const cord=[[0,0,3],[a*11,-7.4,4],[a*21,-8,5],[a*25,-4,5],[a*23,3,4],[a*17,8,3],
      [a*11,7,2],[a*2,1,2]];
    thread(bow,"Silk bow",silk,cord,2.31,34,8);
    thread(bow,"Silk highlight",f.silk,cord.map(([x,y,z])=>[x,y-.76,z+1.86]),.45,33,5);
  }
  for(const x of [-2.8,0,2.8])thread(bow,"Winding",silk,[[x,-4,1],[x-1,-2,6],[x+1,2,6],[x,4,1]],1.71,12,6);
  thread(bow,"Tie cord",silk,[[0,3,2],[-2*s,14,2],[-9*s,34,7],[-14*s,46,14]],1.87,20);
  const end=tassel(bow,"Bow tassel",[-14*s,45,13],.976,pi+.228*s);
  end.rotation.x=.084;
  return bow;
}

export function sleeve(parent,f,s) {
  const shoulder=group(parent,"Upper arm"),forearm=group(parent,"Forearm");
  const up=sleeveSurface(bellSleeve,true,s),lo=sleeveSurface(outerCuff,false,s);
  const update=bridge(parent,shoulder,forearm,f,up,lo);
  patch(shoulder,"Sleeve",f.night,82,36,(u,v)=>up(u,mix(44,136,v)));
  for(const [y,h,m,r] of [[43,2.19,f.pearl,.82],[46,2.1,f.trim,.73],
      [61.4,9.63,f.pearl,.73],[70,2.18,f.silver,.75],[74,3.43,f.trim,.83],
      [117.8,8.46,f.pearl,1.1],[125.8,2.1,f.silver,1.27]]){
    piping(shoulder,up,y,h,r,m);
  }
  const trim=knot(shoulder,f,s);
  // Wide folded cuff. The vermilion facing follows the same cut all the
  // way to the underside instead of plugging the wrist opening.
  patch(forearm,"Lower sleeve",f.night,82,15,(u,v)=>lo(u,mix(137,164,v)));
  patch(forearm,"Cuff facing",f.silk,82,12,(u,v)=>{
    const theta=v*pi;
    return lo(u,164+2.8*Math.sin(theta),-2.8+2.8*Math.cos(theta));
  });
  patch(forearm,"Sleeve interior",f.silk,82,19,(u,v)=>{
    const [x,y,z]=lo(u,164-67*v,-5.56);
    const scale=1.-.66*smooth(.21,1.,v);
    return [x*scale,y,z*scale];
  });
  shell(forearm,"Forearm skin",complexion(false),
    [[92,27.4,25.3,0],[128,24,22,0],[153,22,21.9,0],
     [178,20.05,18.8,0],[184,19.73,17,0],[198,16.8,13,0]],
    {nx:40,ny:21});
  shell(forearm,"Bracelet",f.trim,
    [[177,20.9,19.8,0],[179,21.8,20.3,0],[185,21.27,19.72,0],[187,20.4,18.92,0]],{nx:42,ny:9});
  for(const y of [177.2,184.7]){
    shell(forearm,"Bracelet rim",f.silver,[[y,21.59,20.25,0],[y+.97,21.67,20.4,0]],{nx:42,ny:2});
  }
  for(const [y,h,m] of [[139,1.55,f.silver],[142,10.44,f.pearl],[153,1.23,f.silver],[159.7,4.15,f.silk]]){
    piping(forearm,lo,y,h,.91,m);
  }
  const drape=group(parent,"Trailing sleeve");
  function cloth(u,v,r=0){
    const a=(u-.5)*TAU,y=mix(-335,43,v),l=1-v;
    const fold=6.7*Math.sin(8*a+.21*l)+1.66*Math.sin(14*a-.21*l)+2.21*Math.sin(5*a-.32*l);
    const radius=r+fold*(.5+.41*l);
    const [x,,z]=ring(overlap,u,y);
    return [x+radius*Math.sin(a)-s*7*l,y+l*l*(6.4*Math.sin(4*a)+6*Math.cos(a)),z+radius*Math.cos(a)];
  }
  patch(drape,"Furisode",f.night,88,46,(u,v)=>cloth(u,v));
  patch(drape,"Red silk lining",f.silk,88,8,(u,v)=>cloth(u,-.027+.074*v,1.41));
  patch(drape,"Lined hem",f.trim,88,5,(u,v)=>{
    const [x,y,z]=cloth(u,-.029,1.27);
    return [x*v,y+9*(1-v),z*v];
  });
  for(const [v,h,m] of [[.042,.011,f.silver],[.062,.032,f.pearl],[.097,.006,f.silver]]){
    patch(drape,"Hem",m,88,3,(u,t)=>cloth(u,v+t*h,1.67));
  }
  // A mitred silk insert runs up the outer fold of each hanging sleeve.
  const ribbon=(u,v,r=1.41)=>{
    const q=(s===1?1:-1)*(.118-.062*smooth(.2,.37,v));
    const w=.067-.05*smooth(.15,.36,v);
    return cloth(.5+q+u*w,v,r);
  };
  patch(drape,"Silver insert",f.pearl,15,39,(u,v)=>ribbon(u-.5,.052+.657*v,1.95));
  for(const j of [-1,1]){
    patch(drape,"Silver stitch",f.stitch,3,42,(u,v)=>ribbon(j*(.66+.061*u),.049+.66*v,1.91));
  }
  patch(drape,"Sleeve tie",f.pearl,17,6,(u,v)=>ribbon(3.8*(u-.5),.369+.039*v,3.81));
  for(const j of [-1,1]){
    const p=ribbon(j*1.31,.389,6.);
    oval(drape,"Rivet",f.silver,p,[3.43,3.43,3.43]);
  }
  const fringe=group(drape,"Fringe",s*27,-339,12);
  tassel(fringe,"Furisode tassel",[0,-6,0],.79);
  return (a,b,c,t,style)=>{
    trim.visible=style.outfit!=="casual";
    drape.visible=style.sleeves!==false&&style.outfit!=="casual";
    aim(shoulder,a,b);aim(forearm,b,c);update();
    const lower=c.clone().sub(b).normalize();
    drape.position.lerpVectors(b,c,.27);
    drape.position.x+=s*13.8;
    drape.position.z-=17;
    drape.rotation.set(-.055,s*-.11,s*.019+lower.x*.19+.031*Math.sin(t*2+s));
    fringe.rotation.z=Math.sin(t*2.4+s)*.11;
  };
}
