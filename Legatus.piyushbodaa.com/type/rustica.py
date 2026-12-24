"""
Legatus Rustica, the display face used on legatus.piyushbodaa.com.

Roman sign-painters wrote public notices with a flat brush held almost upright, which made thin
stems and heavy bars. This script does the same: every letter is a few skeleton strokes, swept with
one flat brush, run past the cap line and the baseline, and cut flat. Spacing and kerning are
measured from the finished shapes.

    pip install -r requirements.txt
    python rustica.py ../src/fonts/legatus-rustica.woff2

Lower-case letters map to the capitals. The font is part of Legatus and is MIT licensed.
"""
import math
import sys

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from shapely import affinity
from shapely.geometry import LineString, MultiPoint, MultiPolygon, Polygon
from shapely.ops import unary_union

H=700.0
class Brush:
    def __init__(s,width,thick,angle,round=4): s.w,s.t,s.a,s.r=width,thick,angle,round
    def poly(s,a=None):
        a=math.radians(s.a if a is None else a); w,t,c=s.w/2,s.t/2,min(s.r,s.t*.45)
        p=[(-w+c,-t),(w-c,-t),(w,-t+c),(w,t-c),(w-c,t),(-w+c,t),(-w,t-c),(-w,-t+c)]
        return [(x*math.cos(a)-y*math.sin(a),x*math.sin(a)+y*math.cos(a)) for x,y in p]
    def soft(s,e=4.2,n=64):
        a=math.radians(s.a); o=[]
        for i in range(n):
            q=2*math.pi*i/n; c,z=math.cos(q),math.sin(q)
            x=s.w/2*math.copysign(abs(c)**(2/e),c); y=s.t/2*math.copysign(abs(z)**(2/e),z)
            o.append((x*math.cos(a)-y*math.sin(a),x*math.sin(a)+y*math.cos(a)))
        X,E=s.ext(); kx=X/max(x for x,_ in o); ky=E/max(y for _,y in o)   # same stem and bar widths as the crisp brush
        return [(x*kx,y*ky) for x,y in o]
    def ext(s): p=s.poly(); return max(x for x,_ in p),max(y for _,y in p)
    def slice(s,dx,dy):           # width of a stroke running along (dx,dy), measured horizontally
        v=[x-y*dx/dy for x,y in s.poly()]; return max(v)-min(v)
def line(x0,y0,x1,y1): return [(x0,y0),(x1,y1)]
def bez(p0,p1,p2,p3,n=56):
    return [tuple((1-t)**3*a+3*(1-t)**2*t*b+3*(1-t)*t*t*c+t**3*d for a,b,c,d in zip(p0,p1,p2,p3)) for t in (i/n for i in range(n+1))]
def chain(*segs):
    o=list(segs[0])
    for s in segs[1:]: o+=s[1:]
    return o
def sweep(B,pts):
    if len(pts)>4:                       # a curve: soft brush, crisp ends
        body=_sweep(B.soft(),pts); ends=[Polygon([(px+x,py+y) for px,py in B.poly()]) for x,y in (pts[0],pts[-1])]
        return unary_union([body]+ends)
    return _sweep(B.poly(),pts)
def _sweep(nib,pts):
    hulls=[];prev=None
    for x,y in pts:
        cur=[(px+x,py+y) for px,py in nib]
        if prev: hulls.append(MultiPoint(prev+cur).convex_hull)
        prev=cur
    return unary_union(hulls)
def quarter(x0,y0,x1,y1,k,first):      # squarish quarter curve; first='h' leaves horizontally, 'v' vertically
    return bez((x0,y0),(x0+(x1-x0)*k,y0),(x1,y1+(y0-y1)*k),(x1,y1)) if first=='h' else bez((x0,y0),(x0,y0+(y1-y0)*k),(x1+(x0-x1)*k,y1),(x1,y1))

def glyphs(B,n=1.0,k=.62,foot=34,over=8,feet='IFPTY17'):
    X,E=B.ext(); b,t=E,H-E; m=H*.5+22; EX=160; st=2*X
    w=lambda v:v*n
    S=lambda p:sweep(B,p); g={}
    ROUND=set('CGOQSUJ0235689&')
    def put(ch,*parts,lo=None,hi=None):
        p=unary_union([q for q in parts if q is not None])
        o=over if ch in ROUND else 0
        lo=(-o if lo is None else lo); hi=(H+o if hi is None else hi)
        p=p.buffer(7,join_style=2,mitre_limit=3).buffer(-7,join_style=2,mitre_limit=3)
        p=p.buffer(-5,join_style=2,mitre_limit=3).buffer(5,join_style=2,mitre_limit=3)
        g[ch]=p.intersection(Polygon([(-900,lo),(2400,lo),(2400,hi),(-900,hi)]))
    stem=lambda x,y0=-EX,y1=H+EX:S(line(x,y0,x,y1))
    def dl(x0,xH,y0=-EX,y1=H+EX):       # diagonal through (x0, baseline) and (xH, cap line)
        f=lambda y:x0+(xH-x0)*y/H
        return S(line(f(y0),y0,f(y1),y1))
    bar=lambda x0,x1,y:S(line(x0,y,x1,y))
    ft=lambda ch,x,l=1,r=1:bar(x-foot*l,x+foot*r,b) if ch in feet else None
    tO,bO=t+over,b-over
    sl=lambda x0,xH:B.slice(xH-x0,H)
    # ---- letters
    d=(sl(w(120),0)-sl(0,w(120)))/2
    ax=w(112); put('A',dl(0,ax),dl(w(250),ax+d),bar(w(44),w(206),b+128))
    bw=w(176); put('B',stem(0),bar(0,w(70),t),S(chain(line(w(60),t,w(70),t),quarter(w(70),t,bw,t-128,k,'h'),quarter(bw,t-128,w(70),m,k,'v'),line(w(70),m,0,m))),
        S(chain(line(w(60),m,w(74),m),quarter(w(74),m,w(200),m-150,k,'h'),quarter(w(200),m-150,w(74),b,k,'v'),line(w(74),b,0,b))))
    cw=w(212); cx=w(104)
    Cpath=chain(bez((cw,t-104),(cw,t-22),(w(168),tO),(cx,tO)),quarter(cx,tO,0,t-190,k,'h'),line(0,t-190,0,b+190),quarter(0,b+190,cx,bO,k,'v'),bez((cx,bO),(w(168),bO),(cw,b+22),(cw,b+104)))
    put('C',S(Cpath))
    dw=w(206); put('D',stem(0),S(chain(line(0,t,w(62),t),quarter(w(62),t,dw,t-196,k,'h'),line(dw,t-196,dw,b+196),quarter(dw,b+196,w(62),b,k,'v'),line(w(62),b,0,b))))
    put('E',stem(0),bar(0,w(166),t),bar(0,w(134),m-4),bar(0,w(174),b))
    put('F',stem(0),bar(0,w(168),t),bar(0,w(134),m-20),ft('F',0,.9,1.1))
    put('G',S(chain(Cpath[:-57],quarter(cx,bO,cw,b+190,k,'h'),line(cw,b+190,cw,m-70))),bar(w(122),cw,m-70))
    hw=w(196); put('H',stem(0),stem(hw),bar(0,hw,m-4))
    put('I',stem(0),ft('I',0,1.05,1.05))
    put('J',S(chain(line(w(112),H+EX,w(112),b+128),quarter(w(112),b+128,w(26),bO,k,'v'),line(w(26),bO,w(-26),bO))))
    put('K',stem(0),S(line(w(6),m-86,w(196)+w(190)*EX/(H-m+86),H+EX)),S(line(w(52),m-10,w(214)+w(162)*EX/(m-10),-EX)))
    put('L',stem(0),bar(0,w(170),b))
    m1,m2,m3,m4=0,w(40),w(150),w(260); put('M',dl(m1,m2),dl(m3-d,m2+d),dl(m3,m4),dl(w(306)+d,m4+d))
    s=sl(w(196),0); put('N',stem(0),dl(w(196)+X-s/2,-X+s/2),stem(w(196)))
    ow=w(212)
    Opath=chain(quarter(ow/2,tO,0,t-200,k,'h'),line(0,t-200,0,b+200),quarter(0,b+200,ow/2,bO,k,'v'),quarter(ow/2,bO,ow,b+200,k,'h'),line(ow,b+200,ow,t-200),quarter(ow,t-200,ow/2,tO,k,'v'))
    put('O',S(Opath))
    pw=w(188); put('P',stem(0),S(chain(line(0,t,w(66),t),quarter(w(66),t,pw,t-150,k,'h'),quarter(pw,t-150,w(66),m-72,k,'v'),line(w(66),m-72,0,m-72))),ft('P',0,.9,1.1))
    put('Q',S(Opath),S(bez((ow*.46,b-6),(ow*.64,b-66),(ow*.95,b-118),(ow*1.42,b-104))),lo=-300)
    rw=w(180); put('R',stem(0),S(chain(line(0,t,w(66),t),quarter(w(66),t,rw,t-138,k,'h'),quarter(rw,t-138,w(66),m-30,k,'v'),line(w(66),m-30,0,m-30))),S(line(w(92),m-62,w(206)+w(114)*EX/(m-62),-EX)))
    sw=w(196)
    put('S',S(chain(bez((sw,t-100),(sw,t-14),(w(150),tO),(w(98),tO)),quarter(w(98),tO,0,t-128,k,'h'),bez((0,t-128),(0,m-20),(sw,m+34),(sw,b+138)),quarter(sw,b+138,w(98),bO,k,'v'),bez((w(98),bO),(w(46),bO),(0,b+14),(0,b+104)))))
    tw=w(112); put('T',bar(-tw,tw,t),stem(0,-EX,t),ft('T',0,1.1,1.1))
    uw=w(196); put('U',S(chain(line(0,H+EX,0,b+170),quarter(0,b+170,uw/2,bO,k,'v'),quarter(uw/2,bO,uw,b+170,k,'h'),line(uw,b+170,uw,H+EX))))
    put('V',dl(w(124)-d,0),dl(w(124),w(240)))
    put('W',dl(w(90)-d,0),dl(w(90),w(172)),dl(w(268)-d,w(172)+d),dl(w(268),w(356)))
    put('X',dl(w(222),w(6)),dl(0,w(218)))
    yj=m-44; xj=w(116); put('Y',S(line(xj,yj,0-(xj)*EX/(H-yj),H+EX)),S(line(xj,yj,w(232)+w(116)*EX/(H-yj),H+EX)),stem(xj,-EX,yj),ft('Y',xj,1.05,1.05))
    put('Z',bar(w(6),w(200),t),S(line(w(4),b,w(204),t)),bar(0,w(208),b))
    # ---- figures
    zw=w(196); put('0',S(chain(quarter(zw/2,tO,0,t-200,k,'h'),line(0,t-200,0,b+200),quarter(0,b+200,zw/2,bO,k,'v'),quarter(zw/2,bO,zw,b+200,k,'h'),line(zw,b+200,zw,t-200),quarter(zw,t-200,zw/2,tO,k,'v'))))
    put('1',stem(0),S(line(0,t-4,w(-66),t-54)),ft('1',0,1.25,1.25))
    put('2',S(chain(bez((0,t-110),(0,t-16),(w(44),tO),(w(98),tO)),quarter(w(98),tO,w(192),t-146,k,'h'),bez((w(192),t-146),(w(192),m-56),(w(40),b+150),(w(4),b)))),bar(0,w(200),b))
    put('3',S(chain(bez((0,t-96),(w(4),t-14),(w(46),tO),(w(94),tO)),quarter(w(94),tO,w(180),t-128,k,'h'),quarter(w(180),t-128,w(84),m,k,'v'),line(w(84),m,w(58),m))),S(chain(line(w(58),m,w(88),m),quarter(w(88),m,w(194),m-146,k,'h'),quarter(w(194),m-146,w(96),bO,k,'v'),bez((w(96),bO),(w(44),bO),(0,b+14),(0,b+100)))))
    put('4',stem(w(156)),S(line(w(156)+w(166)*EX/(H-b-150),H+EX,w(-10),b+150)),bar(w(-10),w(214),b+150),None)
    put('5',bar(w(12),w(180),t),S(line(w(12),t,w(4),m-10)),S(chain(bez((w(4),m-10),(w(40),m+38),(w(194),m+56),(w(194),b+176)),quarter(w(194),b+176,w(96),bO,k,'v'),bez((w(96),bO),(w(44),bO),(0,b+14),(0,b+100)))))
    six=S(chain(bez((w(176),t-20),(w(90),t+6),(0,m+110),(0,b+190)),quarter(0,b+190,w(98),bO,k,'v'),quarter(w(98),bO,w(196),b+150,k,'h'),quarter(w(196),b+150,w(104),m-14,k,'v'),bez((w(104),m-14),(w(50),m-14),(w(10),m-60),(w(4),b+170))))
    put('6',six); put('7',bar(0,w(194),t),S(bez((w(192),t),(w(150),m+20),(w(92),m-120),(w(84),-EX))),ft('7',w(84),.95,1.1))
    put('8',S(chain(quarter(w(98),tO,w(10),t-120,k,'h'),quarter(w(10),t-120,w(98),m+8,k,'v'),quarter(w(98),m+8,w(186),t-120,k,'h'),quarter(w(186),t-120,w(98),tO,k,'v'))),S(chain(quarter(w(98),m+8,0,m-150,k,'h'),quarter(0,m-150,w(98),bO,k,'v'),quarter(w(98),bO,w(196),m-150,k,'h'),quarter(w(196),m-150,w(98),m+8,k,'v'))))
    g['9']=affinity.rotate(g['6'],180,origin=(w(98),350))
    # ---- punctuation
    q=20; dot=lambda x,y:bar(x-q,x+q,y)
    P=lambda ch,*p:g.__setitem__(ch,unary_union(p))
    P('.',dot(0,b)); P(':',dot(0,b),dot(0,m-4)); P('·',dot(0,m-10)); P(',',dot(0,b),S(line(q-2,b,q-34,b-104))); P(';',dot(0,m-4),dot(0,b),S(line(q-2,b,q-34,b-104)))
    top=t+14
    P("'",S(line(0,top,0,top-70))); P('’',S(line(12,top,-16,top-84))); P('‘',S(line(-16,top,12,top-84))); P('”',S(line(12,top,-16,top-84)),S(line(112,top,84,top-84))); P('“',S(line(-16,top,12,top-84)),S(line(84,top,112,top-84)))
    P('-',bar(0,84,m-14)); P('–',bar(0,170,m-14)); P('/',S(line(0,-40,150,H+40)))
    g['!']=unary_union([S(line(0,b+196,0,H+EX)),dot(0,b)]).intersection(Polygon([(-200,-5),(200,-5),(200,H),(-200,H)]))
    P('?',S(chain(bez((0,t-104),(0,t-14),(w(44),t),(w(94),t)),quarter(w(94),t,w(184),t-134,k,'h'),bez((w(184),t-134),(w(184),m-20),(w(92),m),(w(92),b+196)))),dot(w(92),b))
    put('&',S(chain(bez((w(236),-40),(w(190),b+90),(w(26),t-170),(w(26),t-110)),quarter(w(26),t-110,w(92),tO,k,'v'),quarter(w(92),tO,w(156),t-116,k,'h'),bez((w(156),t-116),(w(156),m+10),(0,m-10),(0,b+136)),quarter(0,b+136,w(90),bO,k,'v'),bez((w(90),bO),(w(170),bO),(w(214),b+90),(w(222),m-70)))))
    P('+',bar(0,170,m-20),S(line(85,m-130,85,m+90)))
    return g

# ---------- optical spacing ----------
def profiles(poly, step=14):
    minx,miny,maxx,maxy=poly.bounds; ys=[y for y in range(-140,int(H)+60,step)]
    L,R={}, {}
    for y in ys:
        c=poly.intersection(LineString([(minx-10,y+.37),(maxx+10,y+.37)]))
        if c.is_empty: continue
        a,_,z,_=c.bounds; L[y]=a; R[y]=z
    return L,R
def pair_gap(Ra,Lb,ys,depth):
    ma=max(Ra.values()); mb=min(Lb.values())
    tot=0; n=0; mn=1e9
    for y in ys:
        ga=min(ma-Ra[y],depth) if y in Ra else depth
        gb=min(Lb[y]-mb,depth) if y in Lb else depth
        tot+=ga+gb; n+=1; mn=min(mn,(ma-Ra[y] if y in Ra else 1e9)+(Lb[y]-mb if y in Lb else 1e9))
    return tot/n, mn

def build(out, name, brush, target, depth=70, mingap=30, space=150, simplify=.4, **kw):
    G=glyphs(brush, **kw)
    names={}; order=['.notdef','space']; cmap={32:'space',0xA0:'space'}
    special={'.':'period',':':'colon','·':'periodcentered',',':'comma',';':'semicolon',"'":'quotesingle','’':'quoteright','‘':'quoteleft','“':'quotedblleft','”':'quotedblright','-':'hyphen','–':'endash','/':'slash','!':'exclam','?':'question','&':'ampersand','+':'plus'}
    digits=dict(zip('0123456789','zero one two three four five six seven eight nine'.split()))
    prof={}; geo={}
    for ch,p in G.items():
        gn=special.get(ch) or digits.get(ch) or ch
        names[ch]=gn; order.append(gn); cmap[ord(ch)]=gn
        if ch.isalpha(): cmap[ord(ch.lower())]=gn
        minx=p.bounds[0]; p=affinity.translate(p,-minx,0).simplify(simplify); geo[ch]=p; prof[ch]=profiles(p)
    ys=[y for y in range(int(-.02*H),int(H),14)]
    # sidebearings from self-pair, then kern the difference
    adv={}; lsb={}
    for ch in G:
        L,R=prof[ch]; g,mn=pair_gap(R,L,ys,depth); s=max(target-g, mingap-mn); lsb[ch]=s/2
        adv[ch]=(geo[ch].bounds[2]-geo[ch].bounds[0])+s
    gl={}; pen=TTGlyphPen(None); pen.moveTo((60,0));pen.lineTo((60,700));pen.lineTo((300,700));pen.lineTo((300,0));pen.closePath(); gl['.notdef']=pen.glyph(); gl['space']=TTGlyphPen(None).glyph()
    metrics={'.notdef':(360,60),'space':(space,0)}
    for ch,p in geo.items():
        pen=TTGlyphPen(None); q=affinity.translate(p,lsb[ch],0)
        polys=q.geoms if isinstance(q,MultiPolygon) else [q]
        for poly in polys:
            rings=[(poly.exterior,True)]+[(r,False) for r in poly.interiors]
            for r,ext in rings:
                c=[(round(x),round(y)) for x,y in r.coords[:-1]]
                c=[v for i,v in enumerate(c) if v!=c[i-1]]
                if len(c)<3: continue
                if (r.is_ccw)==ext: c=c[::-1]   # TrueType: outer clockwise
                pen.moveTo(c[0]); [pen.lineTo(v) for v in c[1:]]; pen.closePath()
        gg=pen.glyph(); gl[names[ch]]=gg
        metrics[names[ch]]=(round(adv[ch]), round(lsb[ch]))
    fb=FontBuilder(1000,isTTF=True); fb.setupGlyphOrder(order); fb.setupCharacterMap(cmap); fb.setupGlyf(gl)
    glyf=fb.font['glyf']; metrics={k:(a,getattr(glyf[k],'xMin',0) or 0) for k,(a,_) in metrics.items()}
    fb.setupHorizontalMetrics(metrics); fb.setupHorizontalHeader(ascent=760,descent=-180)
    fb.setupNameTable({'familyName':name,'styleName':'Regular','copyright':'Copyright 2026 Piyush Bodaa','licenseDescription':'MIT License','licenseInfoURL':'https://opensource.org/license/mit'})
    fb.setupOS2(sTypoAscender=760,sTypoDescender=-180,usWinAscent=800,usWinDescent=200,sCapHeight=700,sxHeight=700); fb.setupPost()
    kern=[]
    for a in G:
        for c in G:
            g,mn=pair_gap(prof[a][1],prof[c][0],ys,depth); want=max(target-g, (58 if a in '.,:;' or c in '.,:;' else mingap)-mn); k=round(want-(lsb[a]+lsb[c]))
            if abs(k)>=5: kern.append(f"pos {names[a]} {names[c]} {k};")
    fea="languagesystem DFLT dflt; languagesystem latn dflt;\nfeature kern {\n lookup K useExtension {\n"+"\n".join(kern)+"\n } K;\n} kern;"
    addOpenTypeFeaturesFromString(fb.font,fea)
    if out.endswith('.woff2'): fb.font.flavor='woff2'
    fb.save(out)
    print(name,len(order),'glyphs',len(kern),'kern pairs')

if __name__=='__main__':
    build(sys.argv[1], 'Legatus Rustica', Brush(140,45,83), target=78, n=.93, foot=32)
