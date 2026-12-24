"""Drives the real app through its control port: trims, slips and lengths of reversed clips.
usage: python3 drive.py <loopcraft binary> <empty output folder>"""
import array, json, os, platform, secrets, socket, struct, subprocess, sys, time, wave, math
PITCH = 17
B, folder = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
os.makedirs(folder + '/home', exist_ok=True)
out, TAKE, TOKEN, SR = folder + '/t', folder + '/take.wav', secrets.token_hex(32), 44100
MAC = platform.system() == 'Darwin'
with wave.open(TAKE, 'wb') as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
    w.writeframes(b''.join(struct.pack('<h', int(20000 * (0.2 + 0.6 * i / (3 * SR)) * math.sin(i * 0.03 + (i / SR) ** 2 * 40))) for i in range(3 * SR)))
def samples(path):
    """The first channel of a WAV file, as 16-bit numbers."""
    data = open(path, 'rb').read(); at, fmt = 12, None
    while at < len(data):
        name, size = data[at:at + 4], struct.unpack('<I', data[at + 4:at + 8])[0]; body = data[at + 8:at + 8 + size]; at += 8 + size + size % 2
        if name == b'fmt ': fmt = struct.unpack('<HHIIHH', body[:16]); sub = struct.unpack('<H', body[24:26])[0] if fmt[0] == 0xFFFE else fmt[0]
        if name == b'data': break
    ch, rate, bits = fmt[1], fmt[2], fmt[5]; assert rate == SR, rate
    if sub == 3: v = array.array('f' if bits == 32 else 'd', body[:len(body) // (bits // 8) * (bits // 8)]); return [x * 32767 for x in v[::ch]]
    n = bits // 8; return [int.from_bytes(body[i:i + n], 'little', signed=True) / (1 << (bits - 16)) for i in range(0, len(body) - n + 1, n * ch)]
env = dict(os.environ, HOME=folder + '/home'); x = None
if not MAC:
    env.update(DISPLAY=':99', WINIT_UNIX_BACKEND='x11'); env.pop('WAYLAND_DISPLAY', None)
    x = subprocess.Popen(['Xvfb', ':99', '-screen', '0', '1600x1000x24'], stderr=subprocess.DEVNULL); time.sleep(1)
app = subprocess.Popen([B, '--control', '9878', '--control-token', TOKEN], env=env, stdout=open(out + '.log', 'w'), stderr=subprocess.STDOUT)
bad=[]
try:
    for _ in range(100):
        try: s=socket.create_connection(('127.0.0.1',9878)); break
        except OSError: time.sleep(.3)
    f=s.makefile('rw'); n=0
    def req(m,p={}):
        global n; n+=1
        f.write(json.dumps({'id':n,'method':m,'params':p})+'\n'); f.flush()
        r=json.loads(f.readline()); assert r.get('ok',True) and not r.get('error'),(m,p,r); return r.get('result',r)
    req('auth',{'token':TOKEN})
    ex=lambda c,p={}:req('engine.execute',{'command':c,'params':p})
    clips=lambda:[{'audio':{},**c} for c in req('engine.inspect')['project']['clips']]
    show=lambda c:(c['start'],c['len'],c.get('offset',0),c.get('untrimmed'))
    def rect():
        for _ in range(20):
            all_=req('ui.widgets'); all_=all_ if isinstance(all_,list) else all_.get('widgets',all_)
            w=[q for q in all_ if q.get('id')=='playlist.clip.0']
            if w: break
            time.sleep(.2)
        if not w: req('ui.screenshot',{'path':out+'-none.png'}); print([q.get('id') for q in all_][:400])
        assert w,'no clip widget'
        return [w[-1][k] for k in 'xywh']
    def pcm(tag):
        p=f'{out}-{tag}.wav'
        if os.path.exists(p): os.remove(p)
        ex('file.export',{'path':p,'mode':'song','format':'wav'})
        size=-1
        for _ in range(100):
            now=os.path.getsize(p) if os.path.exists(p) else -1
            if now>1000 and now==size: break
            size=now; time.sleep(.2)
        return samples(p)
    def err(a,b,lo,hi,shift=0):
        # the worst difference between seconds lo and hi, a few samples of play allowed; edges fade
        lo,hi=int(lo*SR)+400,int(hi*SR)-400; g=lambda v,i:v[i] if 0<=i<len(v) else 0
        return min(max(abs(g(a,i)-g(b,i+shift+d)) for i in range(lo,hi,7)) for d in range(-3,4))
    def check(what,e,peak):
        ok=e<0.03*peak; print(('ok   ' if ok else 'BAD  ')+what,'difference',e,'of peak',peak)
        if not ok: bad.append(what)
    def drag(a,b,y,**k): req('ui.drag',{'from':[a,y],'to':[b,y],**k}); time.sleep(.6)
    def scene(name,beats,setup=lambda ch:None):
        ex('file.new'); ch=ex('channel.add',{'kind':'sampler','sample':TAKE})['channel']; ex('transport.tempo',{'bpm':60})
        ex('playlist.addClip',{'audio':ch,'track':0,'start':0,'len':beats*96}); ex('playlist.clipProps',{'clip':0,'reversed':True}); ex('playlist.snap',{'snap':'beat'}); ex('playlist.addClip',{'pattern':0,'track':6,'start':0,'len':480}); setup(ch)
        ex('playlist.zoomFit'); time.sleep(.6)
        whole=clips()[0]; a=pcm(name+'-0'); peak=max(map(abs,a)); secs=lambda c:(c['start']/96,(c['start']+c['len'])/96)
        x0,y0,w,h=rect(); beat=w/beats; y=y0+h-8
        drag(x0+2,x0+2+beat,y); c=clips()[0]; b=pcm(name+'-1')
        assert (c['start'],c['start']+c['len'])==(96,beats*96),show(c)
        T=SCALE.get(name,1.0)
        check(f'{name}: start a beat later {show(c)}',err(a,b,1*T,beats*T),peak)
        x1,_,w1,_=rect(); drag(x1+w1-2,x1+w1-2-beat,y); c=clips()[0]; b2=pcm(name+'-2')
        assert (c['start'],c['start']+c['len'])==(96,(beats-1)*96),show(c)
        check(f'{name}: end a beat earlier {show(c)}',err(a,b2,1*T,(beats-1)*T),peak)
        req('ui.screenshot',{'path':f'{out}-{name}.png'})
        # saved and opened again
        p=f'{out}-{name}.loopproj'; ex('file.save',{'path':p}); ex('file.new'); ex('file.open',{'path':p}); time.sleep(1)
        i=next(i for i,q in enumerate(clips()) if q.get('reversed')); assert show(clips()[i])==show(c),(show(clips()[i]),show(c))
        check(f'{name}: reopened',err(b2,pcm(name+'-3'),0,beats*T),peak)
        ex('playlist.zoomFit'); time.sleep(.6)
        x2,_,w2,_=rect(); drag(x2+2,x2+2-beat,y); x2,_,w2,_=rect(); drag(x2+w2-2,x2+w2-2+beat,y); c=clips()[i]
        assert c['start']==0,show(c)
        check(f'{name}: both edges back out {show(c)}',err(a,pcm(name+'-4'),0,beats*T),peak)
        return a,peak,beat,y
    SCALE={}; SLIP={'ctrl':True,'alt':True}
    def slip(by_beats,x0,w,beat,y): m=x0+w*.5; drag(m,m+by_beats*beat,y,**SLIP)
    time.sleep(3)
    req('ui.key',{'key':'Escape'}); time.sleep(1); req('ui.screenshot',{'path':out+'-start.png'})
    scene('plain',3)
    scene('silent-tail',4)
    scene('octave-up',3,lambda ch:ex('channel.set',{'channel':ch,'pitch':12}))
    scene('fifth-down',3,lambda ch:ex('channel.set',{'channel':ch,'pitch':-7}))
    scene('loop',4,lambda ch:ex('channel.param',{'channel':ch,'param':'loop','value':1}))
    scene('ping-pong',4,lambda ch:ex('channel.param',{'channel':ch,'param':'loop','value':2}))
    def pitch_step(ch):
        cid=req('engine.inspect')['project']['channels'][ch]['id']
        ex('automation.add',{'target':{'type':'channel-param','channel':cid,'param':PITCH},'points':[[0,0.5],[47,0.5],[48,0.6],[288,0.6]],'place':True})
    scene('pitch-change',3,pitch_step)
    # a slip of a trimmed clip that outlasts its sample
    ex('file.new'); ch=ex('channel.add',{'kind':'sampler','sample':TAKE})['channel']; ex('transport.tempo',{'bpm':60})
    ex('playlist.addClip',{'audio':ch,'track':0,'start':0,'len':384}); ex('playlist.clipProps',{'clip':0,'reversed':True}); ex('playlist.snap',{'snap':'beat'}); ex('playlist.addClip',{'pattern':0,'track':6,'start':0,'len':480}); ex('playlist.zoomFit'); time.sleep(.6)
    x0,y0,w,h=rect(); beat=w/4; y=y0+h-8; drag(x0+2,x0+2+beat,y); a=pcm('slip-0'); m=x0+w*.6
    drag(m,m+beat/2,y,**SLIP); c=clips()[0]; b=pcm('slip-1'); lead=c['untrimmed']['lead']; by=int((96-lead)/96*SR)
    print('slip',show(c)); check('slip half a beat right',err(a,b,1,3.4,by),max(map(abs,a)))
    req('ui.screenshot',{'path':f'{out}-slip.png'})
    ex('edit.undo'); check('slip undone in one step',err(a,pcm('slip-2'),0,4),max(map(abs,a)))

    def fresh(beats,start=0,setup=lambda ch:None):
        ex('file.new'); ch=ex('channel.add',{'kind':'sampler','sample':TAKE})['channel']; ex('transport.tempo',{'bpm':60})
        ex('playlist.addClip',{'audio':ch,'track':0,'start':start,'len':beats*96}); ex('playlist.clipProps',{'clip':0,'reversed':True}); ex('playlist.snap',{'snap':'beat'})
        ex('playlist.addClip',{'pattern':0,'track':6,'start':0,'len':480}); setup(ch); ex('playlist.zoomFit'); time.sleep(.6)
        return ch
    # 1. a length set for one clip acts as the same change of length
    renders=[]
    for tag,edit in [('len',{'clip':0,'len':192}),('dlen',{'clips':[0],'dlen':-96})]:
        fresh(3); whole=pcm(tag+'-whole'); ex('playlist.setClip',edit); renders.append(pcm(tag)); print(tag,show(clips()[0]))
        check(tag+': the rest stays',err(whole,renders[-1],0,2),max(map(abs,whole)))
    check('len and dlen sound the same',err(*renders,0,3),max(map(abs,renders[0])))
    # 2. a slip of a clip at half speed, once its trim left no whole play to keep
    fresh(3,setup=lambda ch:ex('channel.param',{'channel':ch,'param':PITCH,'value':-12}))
    x0,y0,w,h=rect(); beat=w/3; y=y0+h-8; drag(x0+2,x0+2+beat,y); c=clips()[0]; print('half speed, trimmed',show(c)); a=pcm('half-0')
    assert c['start']==96 and not c.get('untrimmed'),show(c)
    x1,_,w1,_=rect(); slip(.5,x1,w1,beat,y); c=clips()[0]; print('half speed, slid',show(c)); peak=max(map(abs,a))
    b=pcm('half-1'); gap=lambda by:err(a,b,1,3-by/96,int(by/96*SR))
    # (Without a snap a point of the screen may be a tick or two.)
    best=min(range(1,150),key=gap); print('half speed: moved',best,'ticks')
    check('half speed: moves by the half beat asked',gap(best) if abs(best-48)<=2 else 1e9,peak)
    # 3. an automation clip that starts with the reversed clip
    def octave(ch):
        cid=req('engine.inspect')['project']['channels'][ch]['id']
        ex('automation.add',{'target':{'type':'channel-param','channel':cid,'param':PITCH},'points':[[0,0.75],[288,0.75]]})
        at=len(req('engine.inspect')['project']['automation'])-1; ex('playlist.addClip',{'automation':at,'track':2,'start':96,'len':288})
    fresh(3,96,octave); a=pcm('placed'); fresh(3,96,lambda ch:ex('channel.param',{'channel':ch,'param':PITCH,'value':12})); b=pcm('placed-want')
    fresh(3,96); plain=pcm('placed-plain')
    check('a curve placed at its start sets its pitch',err(a,b,1,2.4),max(map(abs,b))); assert err(plain,b,1,2.4)>0.1*max(map(abs,b)),'the pitch changes nothing'
finally:
    app.terminate()
    if x: x.terminate()
print('BAD:',bad if bad else 'none'); sys.exit(1 if bad else 0)
