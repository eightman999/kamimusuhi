import {T} from "./mesh.js";

// All cameras in the resident are orthographic. The difference of two
// depth samples is therefore a distance in mm, without an inverse matrix.
// Symmetric directions cancel on a flat, tilted surface. Keep the two
// passes independent of any dashboard DOM or image behind the canvas.
const vertexShader=`
  varying vec2 at;
  void main() { at=uv; gl_Position=vec4(position.xy,0.,1.); }
`;
const horizon=`
  varying vec2 at;
  uniform highp sampler2D zBuffer;
  uniform float depthRange, fieldHeight;
  uniform vec2 screen;
  float offsetZ(vec2 uv,float centre,float radius) {
    float dz=(centre-texture2D(zBuffer,uv).r)*depthRange;
    float f=dz*inversesqrt(radius*radius+dz*dz);
    return f*(1.-smoothstep(21.+radius,45.+radius,abs(dz)));
  }
  void main(){
    float z=texture2D(zBuffer,at).r;
    if(z>.9999){ gl_FragColor=vec4(0.,1.,0.,1.);return; }
    vec2 pixel=vec2(screen.y/screen.x,1.)/fieldHeight;
    float seed=fract(52.982*fract(dot(gl_FragCoord.xy,vec2(.06711,.00584))));
    float rotation=3.141593*seed;
    vec2 unit=vec2(cos(rotation),sin(rotation));
    float amount=0.;
    float minRadius=max(.97,fieldHeight/screen.y*1.1);
    for(int i=0;i<12;i++) {
      float u=(float(i)+seed)/12.;
      float r=minRadius+u*u*25.;
      vec2 stepUV=pixel*unit*r;
      float a=offsetZ(at+stepUV,z,r);
      float b=offsetZ(at-stepUV,z,r);
      amount+=max(0.,a+b-.046)*(1.-.44*u);
      unit=mat2(-.67549,.73737,-.73737,-.67549)*unit;
    }
    gl_FragColor=vec4(clamp(amount/10.,0.,1.),fract(z*32.),floor(z*32.)/32.,1.);
  }
`;

const composite=`
  varying vec2 at;
  uniform highp sampler2D beauty,zBuffer,contact;
  uniform float depthRange,amount;
  uniform vec2 stepSize,texel;
  uniform float linePx;
  // Use depth discontinuities to lay down the keyline along the near
  // surface. Reject continuous ramps on steep, yet unbroken cloth.
  float line(float centre,vec2 distanceUV,float mm){
    float h=texture2D(zBuffer,at+distanceUV).r;
    float k=texture2D(zBuffer,at-distanceUV).r;
    float d=(max(h,k)-centre)*depthRange;
    float jump=(h+k-2.*centre)*depthRange;
    float outside=step(.9999,max(h,k));
    return mix(smoothstep(2.9,8.0,jump/mm)*smoothstep(3.1,10.,d/mm),1.,outside);
  }
  float inkLine(float z,float radius){
    vec2 stepPx=texel*radius;
    float thickness=max(.92,radius/linePx);
    float x=line(z,vec2(stepPx.x,0.),thickness);
    float y=line(z,vec2(0.,stepPx.y),thickness);
    float v=line(z,stepPx*.7071,thickness);
    float w=line(z,vec2(-stepPx.x,stepPx.y)*.7071,thickness);
    return .45*max(max(x,y),max(v,w))+.55*min(1.,(x+y+v+w)*.34);
  }
  void main(){
    vec4 col=texture2D(beauty,at);
    if(col.a<.002){gl_FragColor=vec4(0.);return;}
    vec3 light=col.rgb/max(col.a,.001);
    float z=texture2D(zBuffer,at).r;
    float s=0.,w=0.;
    if(amount>0.)for(int i=-1;i<=1;i++) for(int j=-1;j<=1;j++) {
      vec2 d=vec2(float(i),float(j));
      vec3 b=texture2D(contact,at+stepSize*d).rgb;
      float diff=(z-(b.b+b.g/32.))*depthRange;
      float k=1./(1.+diff*diff*.11+dot(d,d)*.55);
      s+=b.r*k;w+=k;
    }
    float ao=min(s/max(w,.001),.85);
    light*=exp(-amount*vec3(.731,1.047,.89)*ao);
    // A short highlight shoulder protects silver and pale silk.
    vec3 excess=max(light-.76,vec3(0.));
    light=min(light,vec3(.76))+.255*(1.-exp(-excess*3.92));
    float strength=inkLine(z,max(.96,linePx*.76));
    if(amount>0.)strength=mix(strength,inkLine(z,max(1.26,linePx*1.27)),.385);
    float warm=smoothstep(.023,.157,light.r-light.b);
    // Short internal ridges on the cheek and nose catch the warm fill.
    // Keep the full line on the jaw and the outside of the hand.
    vec2 o=texel*max(1.,linePx*1.6);
    float farthest=max(max(texture2D(zBuffer,at+vec2(o.x,0.)).r,texture2D(zBuffer,at-vec2(o.x,0.)).r),
                       max(texture2D(zBuffer,at+vec2(0.,o.y)).r,texture2D(zBuffer,at-vec2(0.,o.y)).r));
    strength*=1.-.83*warm*smoothstep(.39,.72,light.r)*(1.-smoothstep(19.,53.,(farthest-z)*depthRange));
    vec3 lineColor=mix(vec3(.045,.023,.074),vec3(.126,.029,.039),warm);
    float opacity=smoothstep(.36,.92,col.a)*(1.-smoothstep(.9997,.9999,z));
    float widthScale=clamp(.38+.69*linePx,.62,1.);
    vec3 shaded=mix(light,min(light*.81,lineColor),strength*.893*opacity*widthScale);
    gl_FragColor=vec4(max(shaded,vec3(0.)),col.a);
    #include <colorspace_fragment>
    gl_FragColor.rgb*=gl_FragColor.a;
  }
`;

export function finishing(renderer,fast=false) {
  const gl=renderer.getContext();
  const half=!fast&&!!gl.getExtension("EXT_color_buffer_float")&&
    gl.getInternalformatParameter(gl.RENDERBUFFER,gl.RGBA16F,gl.SAMPLES).includes(4);
  const depth=new T.DepthTexture(1,1,T.UnsignedIntType);
  const beauty=new T.WebGLRenderTarget(1,1,{samples:Math.min(4,renderer.capabilities.maxSamples),
    type:half?T.HalfFloatType:T.UnsignedByteType,depthTexture:depth});
  const contact=new T.WebGLRenderTarget(1,1,{type:half?T.HalfFloatType:T.UnsignedByteType,
    depthBuffer:false,minFilter:T.NearestFilter,magFilter:T.NearestFilter});
  const unit=value=>({value});
  const screen=unit(new T.Vector2()),steps=unit(new T.Vector2());
  const common={zBuffer:unit(depth),depthRange:unit(1.)};
  const plane=new T.PlaneGeometry(2,2);
  const camera=new T.OrthographicCamera(-1,1,1,-1,0,2);
  const pass=(fragmentShader,uniforms)=>{
    const mat=new T.ShaderMaterial({vertexShader,fragmentShader,uniforms:{...common,...uniforms},
      depthWrite:false,depthTest:false,transparent:false,blending:T.NoBlending});
    const quad=new T.Mesh(plane,mat);
    quad.frustumCulled=false;
    return quad;
  };
  const height=unit(1.),gain=unit(1.),texel=unit(new T.Vector2()),linePx=unit(1.);
  const shade=pass(horizon,{fieldHeight:height,screen});
  const resolve=pass(composite,{beauty:unit(beauty.texture),contact:unit(contact.texture),stepSize:steps,amount:gain,texel,linePx});
  const draw=(scene,cam,w,h,amount=1)=>{
    height.value=cam.top-cam.bottom;gain.value=amount;
    common.depthRange.value=cam.far-cam.near;
    const r=Math.min(1,940/Math.max(w,h));
    const W=Math.max(1,Math.ceil(w*r)),H=Math.max(1,Math.ceil(h*r));
    screen.value.set(w,h);
    texel.value.set(1/w,1/h);
    linePx.value=Math.max(.51,Math.min(4.41,h/height.value*1.01));
    steps.value.set(1/W,1/H);
    beauty.setSize(w,h);
    if(amount>0)contact.setSize(W,H);
    renderer.info.autoReset=false;
    renderer.info.reset();
    try {
      renderer.setRenderTarget(beauty);
      renderer.render(scene,cam);
      if(amount>0){
        renderer.setRenderTarget(contact);
        renderer.render(shade,camera);
      }
      renderer.setRenderTarget(null);
      renderer.render(resolve,camera);
    } finally {
      renderer.setRenderTarget(null);
      renderer.info.autoReset=true;
    }
  };
  const dispose=()=>{
    plane.dispose();beauty.dispose();contact.dispose();
    shade.material.dispose();resolve.material.dispose();
  };
  return {draw,dispose};
}
