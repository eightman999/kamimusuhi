import {T,V,TAU,clamp,smooth,bell,color,mesh,satin,mix} from "./mesh.js";

export function rng(seed) {
  let v=seed;
  return ()=>{v=(Math.imul(v,1664525)+1013904223)>>>0;return v/4294967296;};
}

// Freestanding strands are paired ribbons with independently varying
// widths, tips and colors. A single indexed buffer keeps draw calls low.
export class Fibres {
  constructor() {this.p=[];this.rgb=[];this.index=[];this.binding=[];}
  add(n,get) {
    for(let k=0;k<=n;k++) {
      const {pos,side,tint,anchor}=get(k/n,k), i=this.p.length/3;
      this.p.push(pos.x-side.x,pos.y-side.y,pos.z-side.z,pos.x+side.x,pos.y+side.y,pos.z+side.z);
      this.rgb.push(tint.r,tint.g,tint.b,tint.r,tint.g,tint.b);
      if(k<n)this.index.push(i,i+1,i+2,i+2,i+1,i+3);
      if(anchor!==undefined)this.binding.push(anchor);
    }
  }
  finish(parent,name,mat) {
    const geo=new T.BufferGeometry();
    geo.setAttribute("position",new T.Float32BufferAttribute(this.p,3));
    geo.setAttribute("color",new T.Float32BufferAttribute(this.rgb,3));
    geo.setIndex(this.index);
    geo.computeVertexNormals();
    return mesh(parent,name,geo,mat);
  }
}


// Paint one highlight ribbon across the part rather than scattering
// isolated specular reflections over individual hairs. The strand's
// transported tangent steers the split tips of the ink and shine.
export function silverSilk() {
  const mat=satin("#fff",{vertexColors:true,metalness:0,roughness:.91});
  mat.name="Moon silver · cel";
  mat.customProgramCacheKey=()=>"mio-cel-tresses";
  mat.onBeforeCompile=shader=>{
    shader.vertexShader=`
       attribute vec3 hairAxis;
       varying vec3 axis;
       varying vec3 comb;
       varying vec2 lockUV;
    `+shader.vertexShader.replace("#include <begin_vertex>",`
       #include <begin_vertex>
       axis=normalize(normalMatrix*hairAxis);
       comb=position;
       lockUV=uv;
    `);
    shader.fragmentShader=`
      varying vec3 axis;
      varying vec3 comb;
      varying vec2 lockUV;
      float band(float x,float a,float b,float blur) {
        return smoothstep(a-blur,a+blur,x)*(1.-smoothstep(b-blur,b+blur,x));
      }
      float wave(float x){return .5+.5*cos(x);}
    `+shader.fragmentShader.replace("#include <opaque_fragment>",`
      vec3 view=normalize(vViewPosition);
      vec3 n=normal, t=normalize(axis);
      float edge=1.-max(.0,dot(n,view));
      float u=lockUV.x,v=lockUV.y;
      float g=u+.005*sin(17.*v+u)+.009*cos(v*6.+4.*u);
      float mainLight=dot(n,normalize(vec3(-.52,.81,1.1)));
      float hairLine=sin(g*94.+.3*cos(12.*v))+sin(g*141.-.5*cos(6.*v))*.64;
      float pale=smoothstep(.154,.692,diffuseColor.r);
      float tress=wave(41.*g+.26*cos(v*11.));
      float split=wave(79.*g+1.1)*.61+wave(131.*g+.91)*.39;
      float light=mainLight+.123*(tress-.55)+.054*hairLine;
      vec3 dark=mix(vec3(.033,.029,.113),vec3(.206,.209,.382),pale);
      vec3 root=diffuseColor.rgb;
      root*=mix(vec3(1.008,1.052,1.137),vec3(.912,.921,.939),pale);
      vec3 base=mix(root*.73+dark*.19,root*1.031+.013, .48+.52*mainLight);
      float border=smoothstep(.11,.17,light)*.69+.31*smoothstep(-.41,.61,light);
      vec3 fill=mix(dark*.44+base*.51,base,border);
      float arc=comb.y+.00471*comb.x*comb.x;
      float line=arc-67.+5.81*tress+2.83*hairLine;
      float shine=band(line,-4.91-6.71*split,3.07+3.1*split,1.38);
      shine*=smoothstep(.31,.84,light+.16)*smoothstep(17.,59.,comb.z);
      float cloud=exp(-.00152*line*line)*smoothstep(0.,1.,light)*.211;
      float sideLight=dot(n,normalize(vec3(-.68,.21,.83)));
      float satin=band(sideLight+.072*tress,.94,1.27,.012);
      float h=dot(t,normalize(vec3(-.25,.5,.93)));
      float caustics=band(h+.073*split,-.099,.021,.022);
      caustics*=smoothstep(.31,.87,mainLight);
      float angle=wave(g*69.+.123);
      float stripe=smoothstep(.78,.993,angle)*smoothstep(.02,.51,mainLight);
      float crayon=band(hairLine,-1.75,-1.4,.077)*(1.-smoothstep(.006,.028,fwidth(g)));
      float pearl=clamp(.119*stripe+.19*satin+.214*caustics+cloud,0.,1.);
      vec3 reflection=mix(vec3(.505,.644,1.),vec3(1.,1.,1.),pale);
      fill=mix(fill,reflection,pearl);
      float blaze=band(line,-1.23,3.31,1.02)*smoothstep(.11,.67,mainLight);
      fill=mix(fill,vec3(1.,1.,1.),min(1.,shine*.91+blaze*.54));
      fill*=1.-crayon*.211;
      float weave=band(tress+.062*hairLine,.974,1.121,.034);
      fill=mix(fill,reflection,weave*.136*smoothstep(.48,.96,mainLight));
      float lit=step(.756,edge)*smoothstep(.13,.64,dot(n,normalize(vec3(-.83,.27,-.54))));
      fill+=vec3(.097,.146,.227)*lit;
      fill=mix(fill,fill*vec3(.39,.34,.52),.79*smoothstep(.87,.968,edge));
      outgoingLight=fill;
      #include <opaque_fragment>
    `);
  };
  return mat;
}
