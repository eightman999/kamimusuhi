// Render a new albedo map on the 3D surfaces in UV space. No screenshot,
// downloaded textures or appearance of another character are projected here.
import {T,V,ink,color,group,clamp} from "./mesh.js";
import {chartPlan,remap} from "./charts.js";
import {palettesForGlb} from "./palette.js";

const vert=`
  varying vec2 st,source;
  varying vec3 dye,P,N;
  attribute vec2 original,chart;
  attribute vec3 pigment;
  void main(){
    st=chart;source=original;dye=pigment;P=position;N=normal;
    gl_Position=vec4(uv.x*2.-1.,1.-uv.y*2.,0.,1.);
  }`;
const frag=`
  varying vec2 st,source;
  varying vec3 dye,P,N;
  uniform int mode;
  uniform sampler2D iris;
  float spot(vec2 p){return exp(-dot(p,p));}
  float aa(float a){return max(.003,fwidth(a));}
  float threadLine(float r,float w){float f=aa(r);return 1.-smoothstep(w-f,w+f,abs(r));}
  float shippo(vec2 p){
    // Japanese interlocking circles woven into the dark silk.
    vec2 g=fract(p)-.5;
    float h=length(g)-.5,j=length(abs(g)-.5)-.5;
    return max(threadLine(h,.017),threadLine(j,.017));
  }
  float weave(vec2 p){
    vec2 lo=smoothstep(vec2(.27),vec2(.61),fwidth(p));
    vec2 v=cos(p*6.283185)*(1.-lo);
    return v.x*.46+v.y*.34+.21*v.x*v.y;
  }
  void main(){
    vec3 col=dye;
    if(mode==1){
      vec2 p=vec2(abs(P.x),P.y);
      float front=smoothstep(33.,64.,P.z);
      float rouge=spot((p-vec2(39.,-26.5))/vec2(18.,6.25))*front;
      float marks=.092*rouge*smoothstep(.72,.98,sin(p.x*2.87+p.y*1.68));
      col=mix(col,vec3(1.,.197,.149),.082*rouge+marks);
      col=mix(col,vec3(1.,.97,.96),.24*spot((p-vec2(0.,-32.))/vec2(1.54,6.))*front);
      col*=1.-vec3(.054,.097,.098)*smoothstep(47.,74.,p.x);
    }else if(mode==2){
      col=texture2D(iris,source).rgb;
      col=mix(col,vec3(.155,.065,.184),.219*smoothstep(.827,.901,st.y));
    }else if(mode==3){
      float g=source.x+.003*sin(14.*source.y+source.x)+.002*sin(22.*source.y);
      float v=source.y;
      float vein=g*126.+.74*cos(v*11.4);
      float flow=sin(vein)*.36+sin(vein*1.71+v*1.82)*.27+cos(vein*.41)*.33;
      float t=.5+.5*cos(42.*g-.36*cos(11.*v));
      float arc=P.y+.00471*P.x*P.x-67.+6.9*t+4.89*flow;
      float white=threadLine(arc+2.13,4.98+1.71*t+1.45*flow);
      white*=smoothstep(11.,66.,P.z)*smoothstep(.21,.81,abs(N.z));
      float cut=smoothstep(-.91,-.56,-abs(sin(vein*.813)));
      float edge=smoothstep(.71,.98,abs(2.*st.x-1.));
      col*=1.+.103*flow-.112*edge-.066*cut;
      col=mix(col,vec3(1.,.994,1.),.681*white);
      col+=vec3(.105,.143,.237)*smoothstep(.56,.91,flow)*smoothstep(.12,.93,abs(N.z));
      col=mix(col,vec3(.045,.036,.109),.32*threadLine(abs(st.x-.5)-.249,.009));
    }else if(mode==4||mode==5){
      vec2 s=vec2(P.x-.43*P.y,P.y+.43*P.x);
      float silk=weave(s*.87);
      float arcs=shippo(s*.046);
      float motif=arcs*(1.-smoothstep(.12,.42,length(fwidth(s*.046))));
      if(mode==4){
        col+=vec3(.007,.005,.009)*silk+vec3(.011,.009,.017)*motif;
      }else{
        col*=1.+.034*silk;
        col=mix(col,vec3(1.,.957,.924),.135*motif);
      }
    }else if(mode==6){
      col*=1.+.097*weave(P.xy*1.33);
    }else if(mode==7){
      float r=length(st-.5);
      col*=.887+.19*smoothstep(.26,.43,r);
      col+=.16*pow(max(0.,1.-abs(normalize(N).y)),9.);
    }
    gl_FragColor=sRGBTransferOETF(vec4(max(col,vec3(0.)),1.));
  }`;

function materialID(o){
  if(o.name==="Mio · face")return 1;
  if(o.material.map)return 2;
  if(o.geometry.attributes.hairAxis)return 3;
  if(o.material.name.includes("velvet")&&!["Tights","Boots","Black velvet"].includes(o.name))return 4;
  if(["Wrapped silk","Folded lapel","Back silk","Eri","Shoulder yoke"].includes(o.name))return 5;
  if(o.material.name.includes("braid"))return 6;
  if((o.material.metalness??0)>.6)return 7;
  return 0;
}

// The returned plan only contains generated names, UV rectangles and
// material IDs. No dialogue, resident identifiers or file paths are used.
export function makeMap(c,size) {
  if(![2048,4096,8192].includes(size))throw Error("Unsupported sheet size");
  const {tiles,gutter,capacity,occupancy}=chartPlan(c.root);
  const canvas=document.createElement("canvas");
  const renderer=new T.WebGLRenderer({canvas,alpha:true,antialias:false,preserveDrawingBuffer:true});
  if(renderer.capabilities.maxTextureSize<size)throw Error("GPU texture limit");
  // Only render to explicitly-sized framebuffer textures. Chrome can
  // silently scale the default framebuffer below an 8192² viewport.
  renderer.setSize(64,64,false);
  renderer.setClearColor(0,0);
  const scene=new T.Scene(), camera=new T.OrthographicCamera(-1,1,1,-1,.01,5);
  const subjects=new Map(), swatches=new Map(),paint=palettesForGlb();
  for(const tile of tiles){
    const o=tile.o,geo=o.geometry.clone();
    const surface=paint(o,geo);
    const mode=materialID(o), src=o.geometry.attributes;
    const local=remap(o,geo,tile);
    const p=geo.attributes.position;
    geo.setAttribute("original",mode===2||mode===3?src.uv:local);
    geo.setAttribute("chart",local);
    const tint=surface.color.clone();
    let pigment=geo.attributes.color;
    if(!pigment||!surface.vertexColors){
      const buff=new Float32Array(p.count*3);
      for(let i=0;i<p.count;i++)tint.toArray(buff,3*i);
      pigment=new T.BufferAttribute(buff,3);
    }
    geo.setAttribute("pigment",pigment);
    const key=mode===2?o.name:mode;
    if(!swatches.has(key)){
      const mat=new T.ShaderMaterial({vertexShader:vert,fragmentShader:frag,
        uniforms:{mode:{value:mode},iris:{value:o.material.map||null}},
        side:T.DoubleSide,toneMapped:false,blending:T.NoBlending,depthTest:false,depthWrite:false});
      swatches.set(key,mat);
    }
    const flat=new T.Mesh(geo,swatches.get(key));
    flat.frustumCulled=false;
    scene.add(flat);
    subjects.set(o,tile);
  }
  // Ping-pong dilation prevents neighbouring charts bleeding into the
  // first mip levels. RGBA8 holds sRGB values including low velvet tones.
  const target=()=>new T.WebGLRenderTarget(size,size,{depthBuffer:false,magFilter:T.NearestFilter,minFilter:T.NearestFilter});
  let a=target(),b=target();
  renderer.setRenderTarget(a);
  renderer.render(scene,camera);
  const step=`
    varying vec2 point;
    uniform sampler2D image;
    uniform vec2 axis;
    uniform float spread;
    void main(){
      vec4 col=texture2D(image,point);
      if(col.a<.5){
        vec4 p=texture2D(image,point+axis*spread);
        vec4 m=texture2D(image,point-axis*spread);
        col=(p+m)/max(1.,p.a+m.a);
      }
      gl_FragColor=col;
    }`;
  const params={image:{value:a.texture},axis:{value:new T.Vector2()},spread:{value:1}};
  const fill=new T.Mesh(new T.PlaneGeometry(2,2),new T.ShaderMaterial({
    vertexShader:"varying vec2 point;void main(){point=uv;gl_Position=vec4(position.xy,0.,1.);}",
    fragmentShader:step,uniforms:params,blending:T.NoBlending,depthTest:false,depthWrite:false}));
  fill.frustumCulled=false;
  for(let stride=1;stride<=gutter*size/capacity;stride*=2){
    for(let i=0;i<2;i++){
      params.image.value=a.texture;params.axis.value.set(i/size,(1-i)/size);params.spread.value=stride;
      renderer.setRenderTarget(b);
      renderer.render(fill,camera);
      [a,b]=[b,a];
    }
  }
  const out=document.createElement("canvas");
  out.height=out.width=size;
  const ctx=out.getContext("2d",{alpha:false,willReadFrequently:true});
  const rows=128, pixels=new Uint8Array(size*rows*4), stripe=ctx.createImageData(size,rows);
  for(let y=0;y<size;y+=rows){
    renderer.readRenderTargetPixels(a,0,size-y-rows,size,rows,pixels);
    for(let row=0;row<rows;row++){
      const lo=(rows-1-row)*size*4;
      stripe.data.set(pixels.subarray(lo,lo+size*4),row*size*4);
    }
    const d=stripe.data;
    for(let i=0;i<d.length;i+=4)if(!d[i+3]){
      d[i]=129;d[i+1]=125;d[i+2]=148;d[i+3]=255;
    }
    ctx.putImageData(stripe,0,y);
  }
  renderer.setRenderTarget(null);
  for(const n of scene.children)n.geometry.dispose();
  for(const m of swatches.values())m.dispose();
  fill.geometry.dispose();fill.material.dispose();
  a.dispose();b.dispose();renderer.dispose();
  const map=new T.CanvasTexture(out);
  map.name="Mio_silk_"+size;map.flipY=false;map.colorSpace=T.SRGBColorSpace;
  const albedo=ink("#fff",{map});
  albedo.name="Mio_Silk";
  return {subjects,map,albedo,occupancy,size};
}
