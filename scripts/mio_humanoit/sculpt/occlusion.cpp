// Visibility of the upper and lower hemisphere at each mesh vertex.
// Rasterize *geometry only*, in normalized sculpt coordinates. No images
// or model-specific attributes leave the authoring machine.
#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <thread>
#include <vector>
namespace {
struct V {
    float x,y,z;
    V operator-(V b) const {return {x-b.x,y-b.y,z-b.z};}
    float dot(V b) const {return x*b.x+y*b.y+z*b.z;}
};
struct Face {int a,b,c;};
struct Axis {V x,y,z;};
constexpr int W=1536;
constexpr float scale=1.32f;
Axis view(int i,int count) {
    float y=1-2*(i+.5f)/count, h=std::sqrt(1-y*y);
    float t=i*2.39996323f;
    float c=std::cos(t), s=std::sin(t);
    return {{c,0,-s},{-s*y,h,-c*y},{s*h,y,c*h}};
}
void draw(const V a,const V b,const V c,float* depth){
    const V u=b-a,v=c-a;
    float det=u.x*v.y-v.x*u.y;
    if(std::abs(det)<1.e-7f)return;
    int x0=std::max(0,int(std::ceil(std::min({a.x,b.x,c.x}))));
    int x1=std::min(W-1,int(std::max({a.x,b.x,c.x})));
    int y0=std::max(0,int(std::ceil(std::min({a.y,b.y,c.y}))));
    int y1=std::min(W-1,int(std::max({a.y,b.y,c.y})));
    for(int y=y0;y<=y1;++y)for(int x=x0;x<=x1;++x){
        float h=x-a.x,k=y-a.y;
        float s=(h*v.y-k*v.x)/det,t=(k*u.x-h*u.y)/det;
        if(s>=0 && t>=0 && s+t<=1.00001f){
            float& e=depth[W*y+x];
            e=std::max(e,a.z+s*u.z+t*v.z);
        }
    }
}
}
extern "C" int bake(int n,int m,const V* p,const V* normals,const Face* f,
                    int views,int threads,float* output){
    if(n<1 || m<1 || threads<1 || threads>8 || views<4)return 1;
    for(int i=0;i<m;i++)if(std::min({f[i].a,f[i].b,f[i].c})<0||
        std::max({f[i].a,f[i].b,f[i].c})>=n)return 2;
    std::vector<std::vector<float>> values(threads,std::vector<float>(2*n));
    std::vector<std::thread> workers;
    for(int id=0;id<threads;++id)workers.emplace_back([&,id]{
        std::vector<V> screen(n);
        std::vector<float> depth(W*W);
        auto& out=values[id];
        for(int j=id;j<views;j+=threads){
            Axis r=view(j,views);
            for(int i=0;i<n;++i){
                V q=p[i]-V{0,500,0};
                screen[i]={W*.5f+scale*q.dot(r.x),W*.5f+scale*q.dot(r.y),q.dot(r.z)};
            }
            std::fill(depth.begin(),depth.end(),-1000);
            for(int i=0;i<m;++i)draw(screen[f[i].a],screen[f[i].b],screen[f[i].c],depth.data());
            for(int i=0;i<n;++i){
                float w=normals[i].dot(r.z);
                if(w<.09f)continue;
                int x=int(screen[i].x+.5f),y=int(screen[i].y+.5f);
                if(x<0||x>=W||y<0||y>=W)continue;
                float d=depth[y*W+x]-screen[i].z;
                float b=.31f+.57f/w;
                out[i]+=w;
                if(d>b)out[n+i]+=w*(.35f+.65f/(1+(d/62)*(d/62))) *
                    std::min(1.f,(d-b)*1.8f);
            }
        }
    });
    for(auto& t:workers)t.join();
    for(int i=0;i<n;++i){
        float weight=0,occ=0;
        for(const auto& v:values){weight+=v[i];occ+=v[n+i];}
        output[i]=occ/std::max(weight,1.e-5f);
    }
    return 0;
}
