import {T,V,mix,clamp,smooth,bell,TAU,mesh,color,group,patch,metal,oval,jewel,thread,ink,satin} from "./mesh.js";
import {Fibres,rng} from "./filaments.js";

export function loop(parent,name,r,d,material,segments=48) {
  return mesh(parent,name,new T.TorusGeometry(r,d,8,segments),material);
}

export function cabochon(parent,name,pos,scale,tear=false) {
  const mount=group(parent,name,...pos), silver=metal("#dbc9bc"),onyx=metal("#49404a");
  const high=color("#d1ffff"),low=color("#073648"),sea=color("#13dee5");
  const shape=(a,t)=>[Math.cos(a)*scale[0]*t*(1-(tear?.31:0)*Math.sin(a)),
    Math.sin(a)*scale[1]*t,scale[2]*Math.sqrt(Math.max(0,1-t*t))];
  oval(mount,"Back plate",onyx,[0,0,-1],[scale[0]*1.08,scale[1]*.97,1.88]);
  const band=Array.from({length:33},(_,i)=>shape(TAU*i/32,1));
  thread(mount,"Sterling bezel",silver,band,1.06,48);
  patch(mount,"Lagoon",ink("#fff",{vertexColors:true}),36,12,
    (u,v)=>shape(u*TAU,v),(u,v)=>{
      const x=v*Math.cos(TAU*u),y=v*Math.sin(TAU*u);
      const c=low.clone().lerp(sea,.79*smooth(.91,-.67,y)+.52*bell((x+.04)/.92,(y+.62)/.29));
      return c.lerp(low,.57*smooth(.63,.99,v)).lerp(high,.63*bell((x-.25)/.39,(y+.54)/.29)).lerp(high,.96*bell((x+.27)/.24,(y-.43)/.18));
    });
  oval(mount,"Reflected pin light",ink("#faffff"),[-.25*scale[0],.41*scale[1],.86*scale[2]],
    [scale[0]*.13,scale[1]*.15,.49]);

  return mount;
}

export function tassel(parent,name,position,size=1,tilt=0,yarn="#90182d") {
  const piece=group(parent,name,...position);
  piece.scale.setScalar(size);piece.rotation.z=tilt;
  const vermilion=satin(yarn,{roughness:.46,metalness:.17}),shade=satin("#471324");
  const pearl=metal("#ca7868");
  oval(piece,"Silk bead",vermilion,[0,0,0],[5.2,5.85,5.2]);
  for(const [y,r,d,m] of [[5,3,.8,shade],[-5.94,3.33,1.13,shade],[-6.34,3.31,.45,pearl]]){
    const band=loop(piece,"Thread binding",r,d,m,20);
    band.position.y=y;band.rotation.x=Math.PI/2;
  }
  const red=color(yarn),wine=color("#2d0916"),shine=color("#b22f43");
  function skirt(a,t,offset=0) {
    const r=3.12+6.63*t**.8+offset;
    return V(r*Math.cos(a)+t*t*1.5,-6.6-34.2*t+.81*Math.sin(6*a)*t**4,r*.81*Math.sin(a));
  }
  patch(piece,"Silk fringe",satin("#fff"),60,12,(u,t)=>skirt(TAU*u,t).toArray(),
    (u,t)=>red.clone().lerp(wine,.39+.34*Math.sin(u*TAU*22)+.21*t));
  const fibres=new Fibres(),rand=rng(701);
  for(let i=0;i<93;i++) {
    const a=TAU*i/93+.045*rand(),d=rand()*2.48,w=.136+.24*rand();
    const colour=wine.clone().lerp(shine,rand()**2);
    fibres.add(7,t=>{
      const pos=skirt(a+t*.08,t,.25+d*.34*t);
      pos.y-=t**6*d;
      return {pos,tint:colour,side:V(w*Math.sin(a),0,-w*Math.cos(a))};
    });
  }
  fibres.finish(piece,"Silk filaments",satin("#ffffff",{vertexColors:true,roughness:.55}));
  return piece;
}

export function crystal(parent) {
  const setting=group(parent,"Aquamarine",92,6,69);
  setting.rotation.y=.399;
  const rim=metal("#ccbdba"),dark=metal("#393240"),silver=metal("#f3e6e6");
  const corners=[[-19.6,18.6],[20.4,5.8],[-6.1,-20.5]];
  const outline=(scale,z)=>corners.map(([x,y])=>[x*scale,y*scale,z]);
  const surround=(r,depth,z,mat)=>{
    const path=outline(r,z);
    for(let i=0;i<3;i++){
      const a=path[i],b=path[(i+1)%3];
      thread(setting,"Triangular setting",mat,[a,b],depth,5,8);
      oval(setting,"Rounded corner",mat,a,[depth,depth,depth]);
    }
  };
  surround(1,2.09,-.4,dark);surround(.951,1.61,1.21,rim);surround(.879,1.17,1.91,dark);
  surround(.858,.44,2.4,silver);
  const p=[],c=[];
  const sides=outline(.889,1.93),inner=outline(.386,7.2);
  function triangle(a,b,d,hex) {
    p.push(...a,...b,...d);
    const lit=color(hex);
    c.push(...lit.clone().multiplyScalar(.71).toArray(),
      ...lit.clone().lerp(color("#eaffff"),.223).toArray(), ...lit.toArray());
  }
  const colors=[["#2acabf","#24aabc","#e0ffff","#8bfafa"],["#99fff9","#76e8dc","#047683","#1396a5"],
    ["#11adbb","#7dfffd","#29ccce","#056b7b"]];
  for(let i=0;i<3;i++){
    const j=(i+1)%3,[aa,bb,cc,dd]=colors[i];
    const a=sides[i],b=sides[j],q=inner[i],r=inner[j];
    const f=a.map((v,k)=>mix(v,b[k],.5)),h=q.map((v,k)=>mix(v,r[k],.5));
    f[2]=3.12;
    triangle(a,b,[0,0,-6.9],"#313440");
    triangle(a,q,f,aa);triangle(q,h,f,bb);triangle(h,r,f,cc);triangle(r,b,f,dd);
  }
  triangle(...inner,"#4cdce0");
  const geo=new T.BufferGeometry();
  geo.setAttribute("position",new T.Float32BufferAttribute(p,3));
  geo.setAttribute("color",new T.Float32BufferAttribute(c,3));
  geo.computeVertexNormals();
  mesh(setting,"Cut aquamarine",geo,ink("#ffffff",{vertexColors:true}));
  oval(setting,"Catch light",ink("#f3ffff"),[-6.4,9.2,5.96],[2.08,1.44,.78]);
  return setting;
}
