import {T,V,satin,smooth,mix,color,patch,group,TAU,curve} from "./mesh.js";

// Three interlocking plies, wound in the rotation-minimizing frame.
export function kumihimo(parent,name,mat,points,radius,pitch=11,count=3) {
  const path=curve(points);
  const length=path.getLength(),turns=length/pitch,steps=Math.ceil(turns*7);
  const frames=path.computeFrenetFrames(steps,false);
  const samples=path.getSpacedPoints(steps);
  const strand=patch(parent,name,mat,6*count,steps,(u,t,i,j)=>{
    const a=TAU*(u*count), b=TAU*(turns*t+Math.min(count-1,Math.floor(u*count))/count);
    const r=radius*(.775+.225*Math.cos(a)), theta=TAU*turns*t+TAU*u;
    const offset=(t<.03?smooth(0,.03,t):smooth(1,.97,t))*.18+.82;
    return samples[j].clone().addScaledVector(frames.normals[j],Math.cos(theta)*r*offset)
      .addScaledVector(frames.binormals[j],Math.sin(theta)*r*offset).toArray();
  });
  return strand;
}

// Broad planes of colour separated by a narrow terminator. A cold
// reflected band is reserved for dark velvet, warm light for silk.
export function textile(base,kind="silk") {
  const mat=satin(base,{roughness:.76,metalness:.01});
  mat.name="Mio · "+kind+" "+base;
  mat.customProgramCacheKey=()=>"mio-costume-"+kind;
  mat.onBeforeCompile=shader=>{
    shader.fragmentShader=shader.fragmentShader.replace("#include <opaque_fragment>",`
      vec3 N=normal;
      float d=dot(N,normalize(vec3(-.66,.81,1.21)));
      float soft=.51+.49*d;
      float edge=1.-abs(N.z);
      float cool=smoothstep(.76,.83,edge)*smoothstep(.39,.62,N.x);
      float middle=smoothstep(.19,.242,d);
      float bright=smoothstep(.788,.861,d);
      vec3 base=diffuseColor.rgb;
      float pale=smoothstep(.19,.64,min(base.r,base.b));
      vec3 shadow=mix(base*vec3(.41,.34,.53),base*vec3(.58,.53,.644),pale);
      vec3 value=mix(shadow,base,soft*.42+middle*.58);
      vec3 sky=mix(vec3(.047,.05,.085),vec3(.176,.187,.201),pale);
      vec3 band=sky*(.24*bright+.36*cool);
      value+=.027*soft*pale;
      float back=smoothstep(.81,.89,edge)*smoothstep(.41,.68,-N.x);
    `+(kind==="velvet"?`
      float fold=dot(N,normalize(vec3(-.56,.172,1.)));
      value+=vec3(.018,.014,.021)*smoothstep(.949,.976,fold);
      value+=vec3(.019,.017,.018)*soft+vec3(.137,.127,.218)*back;
    `:kind==="braid"?`
      value+=vec3(.113,.039,.063)*smoothstep(.893,.93,d);
    `:`
      value+=.032*soft*soft+sky*(.493*back+.22*bright);
    `)+`
      outgoingLight=value+band;
      #include <opaque_fragment>
    `);
  };
  return mat;
}
