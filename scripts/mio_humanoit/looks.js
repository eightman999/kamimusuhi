// Alternative outfits are cut to the same torso and skeletal anchors.
import {group,jewel,oval,thread,patch,shell,TAU,mix,smooth,ink,satin,metal,clamp,profile,ring,color} from "./mesh.js";
import {textile,kumihimo} from "./textiles.js";
import {cabochon,loop} from "./jewelry.js";

export function tailoring(robe,base,belt,f,fit) {
  const gothic=group(robe,"Lace collar"),street=group(robe,"Flight jacket");
  const velvet=textile("#272038","velvet"),berry=textile("#8c1534","braid"),milk=textile("#f9ecff");
  const black=textile("#181729","velvet"),stripe=ink("#72e9dc"),steel=metal("#767783");
  const collar=[[-213,105,97,8],[-192,96,84,3],[-164,80,67,-4],[-144,61,54,-9],
    [-133,44,48,-11],[-114,36.6,41,-14],[-104,34.6,40.4,-14]];
  const yoke=(node,mat)=>{
    shell(node,"Mandarin collar",mat,collar,{nx:62,ny:46});
    for(const y of [-105,-109,-123]){
      const seam=Array.from({length:43},(_,j)=>ring(collar,j/42,y));
      thread(node,"Piping",node===gothic?f.silver:steel,seam,.89,55,5);
    }
  };
  yoke(gothic,velvet);
  const lace=(u,v)=>{
    const a=TAU*(u-.5),r=1+.031*Math.sin(28*a)+.012*Math.cos(49*a);
    return [Math.sin(a)*(67+52*v)*r,-139-72*v-(1.71+v*3.1)*Math.cos(31*a),Math.cos(a)*(61+47*v)*r-2+11*v];
  };
  patch(gothic,"Scalloped collar",milk,190,14,lace);
  patch(gothic,"Lace hem",f.stitch,190,3,(u,v)=>{
    const [x,y,z]=lace(u,.95+.05*v);
    return [x*1.018,y,z*1.018];
  });
  const jewelY=-177;
  const ribbon=group(gothic,"Velvet neck bow",0,jewelY,99);
  for(const s of [-1,1]){
    patch(ribbon,"Folded velvet",berry,26,28,(u,v)=>{
      const y=7*u+(v-.5)*(11+18*Math.sin(2.22*u));
      return [s*(5+29*u+2.7*u*Math.sin(Math.PI*v)),y,10+9*Math.sin(u*Math.PI)+
        (1-u)*2.66*Math.sin(v*TAU)-.71*y];
    });
    patch(ribbon,"Bias cut",berry,16,22,(u,v)=>{
      const y=-v*56+v**8*5*Math.sin(u*Math.PI);
      return [s*(6+6*v+4*Math.sin(v*5)+(u-.5)*12),y,
        15+.481*-y+3*Math.sin(v*5)+1.27*Math.sin(u*TAU)];
    });
    const front=(x,y)=>fit(base,x,y);
    for(const size of [46,53]){
      const path=Array.from({length:19},(_,i)=>{
        const y=-331+i*5.38,x=s*size*(1+.18*Math.sin(Math.PI*i/18));
        return [x,y,front(x,y)+2.79];
      });
      thread(gothic,"Corset seam",size===46?f.silver:velvet,path,size===46?.78:1.72,28);
    }
    for(let i=0;i<4;i++){
      const a=-327+i*21;
      const cord=Array.from({length:11},(_,k)=>{
        const x=s*(19-k*3.8),y=a+k*2.1;
        return [x,y,front(x,y)+3+(s<0?1.5:0)];
      });
      thread(gothic,"Lacing",berry,cord,1.43);
      oval(gothic,"Eyelet",f.silver,cord[0],[2.61,2.61,1.73]);
    }
  }
  cabochon(ribbon,"Cameo",[0,1,14],[7.61,9.33,5.46]);
  const hem=[[-453,122,100,-2],[-442,121,101,-2],[-422,106,91,1],[-397,102,86,1],
    [-357,109,88,2],[-336,111,94,4],[-314,105,92,7]];
  shell(street,"Jacket waist",f.base,hem,{nx:90,ny:46,edit:([x,y,z],u)=>{
    const r=1+(.022*Math.sin(TAU*13*u+.02*y)+.014*Math.sin(TAU*21*u-.032*y))*smooth(-314,-344,y);
    return [x*r,y,z*r];
  }});
  shell(street,"Lower ribbing",black,[[-454,129,110,-1],[-437,124,107,-1],[-426,117,100,-1]]);
  yoke(street,black);
  for(const y of [-442,-430]){
    shell(street,"Elastic seam",steel,[[y,126,109,-1],[y+1.27,126,109,-1]],{nx:44,ny:2});
  }
  const hood=[[-199,119,106,-26],[-174,115,105,-19],[-152,104,97,-11],[-135,77,81,-14],[-126,52,60,-19]];
  shell(street,"Padded hood",black,hood,{edit:([x,y,z])=>[x,y-4*Math.cos(x*.033),z]});
  const zip=(x,y)=>{
    const main=fit(base,x,y);
    const depth=Math.max(y>-346?main:0,y<-315?fit(hem,x,y)+2:0,
      y>=-213?fit(collar,x,y)+1:0,y>=-214&&y<=-126?fit(hood,x,y)+3:0);
    return [x,y,depth+4.1];
  };
  const zipper=Array.from({length:58},(_,i)=>zip(0,-448+i*5.76));
  thread(street,"Zipper tape",black,zipper,4.14,90);
  thread(street,"Steel teeth",steel,zipper.map(([x,y,z])=>[x,y,z+4.27]),1.56,90);
  const tab=zip(0,-207);
  const pull=loop(street,"Zip pull",5.35,1.43,steel,20);
  pull.position.set(tab[0],tab[1],tab[2]+8.1);
  jewel(street,"Zip charm",stripe,[0,tab[1]-10,tab[2]+9],[3.86,6.88,2.88]);
  for(const s of [-1,1]){
    const cord=Array.from({length:25},(_,i)=>{
      const x=s*(51+6*Math.sin(i*.18)),y=-158-5.68*i;
      const p=zip(x,y);p[2]+=7.45;
      return p;
    });
    thread(street,"Drawstring",stripe,cord,1.91,42);
    oval(street,"Aglet",steel,cord.at(-1),[2.46,6.53,2.46]);
    const pocket=Array.from({length:14},(_,i)=>zip(s*(82-3*i),-410+i*4.61));
    thread(street,"Pocket",black,pocket,5.37);
    thread(street,"Piping",stripe,pocket.map(([x,y,z])=>[x,y,z+5.14]),1.06);
  }
  return {street,gothic};
}

export function bow(ornament,large){
  const silk=satin("#a82b52"),shade=satin("#682449"),gold=satin("#f5c783");
  const scale=large?1:.36, direction=large?-1:1;
  ornament.scale.setScalar(scale);
  for(const s of [-1,1]){
    patch(ornament,"Folded silk",silk,24,18,(u,v)=>{
      const x=s*(7+u*50+4*Math.sin(Math.PI*v)*u),y=6*u+(v-.5)*(17+24*Math.sin(u*2.2));
      return [x,y,direction*(5+16*Math.sin(u*Math.PI)+(1-u)*4*Math.sin(v*TAU))];
    });
    patch(ornament,"Bow tail",shade,8,20,(u,v)=>{
      const x=s*(7+15*v+6*Math.sin(v*4)+(u-.5)*19);
      return [x,-v*81+v**9*7*Math.sin(u*Math.PI),direction*(12*v+5*Math.sin(v*5))];
    });
    jewel(ornament,"Gold charm",gold,[s*17,-77,direction*9],[4,8,2]);
  }
  oval(ornament,"Knot",shade,[0,0,0],[13,10,12]);
  jewel(ornament,"Filigree",gold,[0,0,direction*11],[7,12,3]);
}
