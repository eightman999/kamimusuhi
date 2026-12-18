import {T,satin,clamp,mix,smooth,V} from "./mesh.js";

// Binary arrays are produced by the offline sculpt. No external runtime
// fetches, dynamic code loading or three-dimensional scans of real people.
export function array(bytes,Type) {
  const data=atob(bytes), a=new Uint8Array(data.length);
  for(let k=0;k<a.length;k++)a[k]=data.charCodeAt(k);
  return new Type(a.buffer);
}

export function sculptedGeometry(source,scale=128) {
  const p=Float32Array.from(array(source.p,Int16Array),v=>v/scale);
  const geo=new T.BufferGeometry();
  geo.setAttribute("position",new T.BufferAttribute(p,3).setUsage(T.DynamicDrawUsage));
  geo.setIndex(new T.BufferAttribute(array(source.index,Uint16Array),1));
  const table=Float32Array.from({length:256},(_,i)=>new T.Color(i*0x10101).r);
  geo.setAttribute("color",new T.BufferAttribute(Float32Array.from(array(source.rgb,Uint8Array),v=>table[v]),3));
  geo.computeVertexNormals();
  return geo;
}

// Peach cel ramps. Face lighting follows the cheek plane, so the bridge
// remains a small accent when viewed from the front.
export function complexion(vertices=true,portrait=false){
  const mat=satin(vertices?"#ffffff":"#ffe3d5",{vertexColors:vertices});
  const heat={value:0};
  mat.name=portrait?"Mio cel face":"Mio cel skin";
  mat.setHeat=x=>heat.value=x;
  mat.customProgramCacheKey=()=>portrait?"mio-face-cel":"mio-skin-cel";
  mat.onBeforeCompile=shader=>{
    shader.uniforms.mioHeat=heat;
    shader.vertexShader="varying vec3 mioP;\n"+shader.vertexShader.replace("#include <begin_vertex>",
      "#include <begin_vertex>\nmioP=position;");
    shader.fragmentShader="varying vec3 mioP;uniform float mioHeat;\nfloat db(vec2 q){return exp(-dot(q,q));}\n"+
      shader.fragmentShader.replace("#include <opaque_fragment>",`
      vec3 N=normal;
      float d=dot(N,normalize(vec3(-.51,.66,.84)));
      vec3 paper=vec3(1.,.791,.692);
      float border=1.-abs(N.z);
    `+(portrait?`
      vec2 p=vec2(abs(mioP.x),mioP.y);
      float front=smoothstep(17.,60.,mioP.z);
      vec3 col=diffuseColor.rgb;
      float warmth=db((p-vec2(41.,-26.))/vec2(20.,9.5))*front;
      col=mix(col,vec3(1.,.259,.229),warmth*(.119+mioHeat*.69));
      float dash=sin(2.98*p.x+1.54*p.y);
      float faint=(.058+.34*mioHeat)*smoothstep(.74,.94,dash)*db((p-vec2(40.,-25.42))/vec2(10.6,2.03));
      col=mix(col,vec3(.974,.16,.113),faint*front);
      float cheek=(1.-smoothstep(.09,.18,d+.41*db((p-vec2(0.,-27.))/vec2(21.,38.))))*
         smoothstep(33.,51.,abs(mioP.x));
      float chinline=(1.-smoothstep(-.73,-.52,N.y))*(1.-smoothstep(31.,54.,mioP.z));
      float fringe=smoothstep(17.,35.,mioP.y);
      float core=max(max(cheek*.64,chinline),.47*fringe);
      float nose=db((p-vec2(1.33,-36.84))/vec2(1.53,3.81))*front;
      col*=1.-vec3(.027,.112,.093)*nose;
      col*=mix(vec3(1.),vec3(.931,.644,.67),core);
      col=mix(col,vec3(1.,.954,.92),.43*front*db((p-vec2(0.,-33.))/vec2(2.,5.33)));
      float rim=step(.91,border)*smoothstep(42.,64.,p.x);
      outgoingLight=col+rim*vec3(.052,.09,.087);
    `:`
      float shadow=1.-smoothstep(.097,.21,d);
      vec3 face=mix(diffuseColor.rgb,paper,.64);
      face=max(face,vec3(.938,.567,.488));
      float rim=smoothstep(.81,.91,border);
      float spec=smoothstep(.925,.98,d);
      outgoingLight=face*mix(vec3(1.04,1.,1.02),vec3(.89,.616,.661),shadow)
        +vec3(.11,.16,.188)*rim+vec3(.052,.109,.122)*spec;
    `)+"\n#include <opaque_fragment>");
  };
  return mat;
}
