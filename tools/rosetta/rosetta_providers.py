"""ROSETTA provider profiles: any OpenAI-compatible endpoint (llama.cpp server, LM Studio, others).
Nothing here starts a server or a container; it only talks to the address you configure.
Profiles (no secrets) live in ~/.config/rosetta-centre/profiles.json; API keys live apart in keys.json (both 0600, folder 0700).
A key is never printed, logged or sent to the window; the window only learns whether one is saved."""
import base64, json, os, re, time, urllib.error, urllib.parse, urllib.request

CONF = os.path.expanduser('~/.config/rosetta-centre')
PROFILES, KEYS = CONF + '/profiles.json', CONF + '/keys.json'
DEFAULTS = {'name': '', 'base_url': 'http://127.0.0.1:8080/v1', 'model': '', 'minutes_per_game': 12, 'max_turns': 50,
            'vision': None, 'tools_ok': None}   # vision/tools_ok: result of the last capability check, None = not checked
class AskError(Exception): pass
PNG_1PX = base64.b64encode(bytes.fromhex(
    '89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d4944415478da63f8ffff3f0005fe02fea7d6a2b30000000049454e44ae426082')).decode()

def _private(path):
    os.makedirs(CONF, mode=0o700, exist_ok=True); os.chmod(CONF, 0o700)
    if not os.path.exists(path):
        fd = os.open(path, os.O_WRONLY | os.O_CREAT, 0o600); os.write(fd, b'{}'); os.close(fd)
    os.chmod(path, 0o600)

def _load(path):
    _private(path)
    try: return json.load(open(path))
    except Exception: return {}

def _save(path, data):
    _private(path); tmp = path + '.tmp'
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'w') as f: json.dump(data, f, indent=1)
    os.replace(tmp, path)

def profiles(): return _load(PROFILES)
def get(name):
    p = profiles().get(name)
    if not p: raise KeyError(f'no provider profile named {name!r}')
    return {**DEFAULTS, **p, 'name': name}

def clean_url(u):
    u = (u or '').strip().rstrip('/')
    pr = urllib.parse.urlparse(u)
    if pr.scheme not in ('http', 'https') or not pr.netloc: raise ValueError('base address must start with http:// or https://')
    return u

def save(p, api_key=None):
    """api_key: None keeps the saved key, '' removes it, text replaces it."""
    name = (p.get('name') or '').strip()
    if not re.fullmatch(r'[\w .\-]{1,40}', name): raise ValueError('profile name: 1-40 letters, digits, space . _ -')
    rec = {k: p.get(k, DEFAULTS[k]) for k in DEFAULTS if k != 'name'}
    rec['base_url'] = clean_url(rec['base_url'])
    rec['minutes_per_game'] = max(1, min(240, int(rec['minutes_per_game']))); rec['max_turns'] = max(5, min(200, int(rec['max_turns'])))
    d = profiles(); d[name] = rec; _save(PROFILES, d)
    if api_key is not None:
        k = _load(KEYS)
        if api_key: k[name] = api_key
        else: k.pop(name, None)
        _save(KEYS, k)

def delete(name):
    d = profiles(); d.pop(name, None); _save(PROFILES, d)
    k = _load(KEYS); k.pop(name, None); _save(KEYS, k)

def has_key(name): return name in _load(KEYS)

def redact(text, p):
    t = str(text)
    for k in (p.get('_key'), _load(KEYS).get(p.get('name', ''))):
        if k: t = t.replace(k, '***')
    return t

def _req(p, path, body=None, timeout=60):
    headers = {'Content-Type': 'application/json'}
    k = p.get('_key') or _load(KEYS).get(p['name'])
    if k: headers['Authorization'] = 'Bearer ' + k
    r = urllib.request.Request(clean_url(p['base_url']) + path, json.dumps(body).encode() if body is not None else None, headers)
    with urllib.request.urlopen(r, timeout=timeout) as f: return json.load(f)

def chat(p, messages, tools=None, max_tokens=3000, temperature=0.6, timeout=900):
    body = {'model': p['model'], 'messages': messages, 'max_tokens': max_tokens, 'temperature': temperature}
    if tools: body['tools'] = tools
    return _req(p, '/chat/completions', body, timeout)

def models(p):
    """Model discovery: GET /models. Returns a list of ids."""
    d = _req(p, '/models', timeout=15)
    return sorted(m.get('id', '') for m in d.get('data', d.get('models', [])) if isinstance(m, dict))

def address_hint(p):
    """Plain help when a server cannot be reached: the usual addresses differ by program, and mixing them up is the common mistake."""
    u = str(p.get('base_url', ''))
    note = ' Ollama usually listens on http://localhost:11434/v1 and a llama.cpp server on http://127.0.0.1:8080/v1.'
    if ':11434' in u: return ' That is the Ollama port: is Ollama running? (A llama.cpp server is on :8080 instead.)'
    if ':8080' in u: return ' That is the usual llama.cpp port: is the server running? (Ollama is on :11434 instead.)'
    return note

def test(p):
    """Connection test. Returns (ok, text)."""
    t = time.time()
    try:
        ms = models(p)
        return True, f'connected in {time.time()-t:.1f}s; {len(ms)} model(s): ' + ', '.join(ms[:8])
    except urllib.error.HTTPError as e: return False, f'HTTP {e.code} {e.reason} (wrong address, or a key is needed)'
    except Exception as e: return False, redact(f'{type(e).__name__}: {e}', p) + address_hint(p)

def capabilities(p):
    """Checks the model can do what the investigator needs. Returns dict of name -> (ok, note); also stores tools_ok / vision."""
    out = {}
    if not p.get('model'): return {'model': (False, 'choose a model first')}
    tool = [{'type': 'function', 'function': {'name': 'add', 'description': 'Add two numbers.',
             'parameters': {'type': 'object', 'properties': {'a': {'type': 'integer'}, 'b': {'type': 'integer'}}, 'required': ['a', 'b']}}}]
    try:
        r = chat(p, [{'role': 'user', 'content': 'Use the add tool to add 17 and 25.'}], tool, max_tokens=800, temperature=0, timeout=180)
        c = r['choices'][0]['message'].get('tool_calls') or []
        a = json.loads(c[0]['function']['arguments']) if c else {}
        out['tool calling'] = (bool(c) and int(a.get('a', 0)) + int(a.get('b', 0)) == 42, 'called add(17, 25)' if c else 'no tool call returned (the investigator needs this)')
    except Exception as e: out['tool calling'] = (False, redact(f'{type(e).__name__}: {e}', p)[:160])
    try:
        r = chat(p, [{'role': 'user', 'content': [{'type': 'text', 'text': 'Describe this image in five words.'},
                  {'type': 'image_url', 'image_url': {'url': 'data:image/png;base64,' + PNG_1PX}}]}], max_tokens=200, timeout=120)
        out['screenshots (vision)'] = (True, 'accepts images')
    except Exception as e: out['screenshots (vision)'] = (False, 'no image input: the investigator will work without looking at screenshots')
    d = profiles()
    saved = d.get(p['name'])
    # Record the result only when the tested address and model are the saved profile's own: a check on an edited, unsaved
    # draft says nothing about the saved one.
    same = saved is not None and saved.get('model') == p.get('model') and \
        str(saved.get('base_url', '')).rstrip('/') == str(p.get('base_url', '')).rstrip('/')
    if same:
        d[p['name']].update(tools_ok=out['tool calling'][0], vision=out['screenshots (vision)'][0]); _save(PROFILES, d)
    return out


ASK_SYSTEM = ('You are the research assistant inside EmuWiz, a game preservation tool. Answer the person\'s question about ONE game using the facts given '
              'and your general knowledge. Say plainly what is known from the facts, what is general knowledge, and what you are guessing. Findings marked '
              'as not shown to apply to this exact file are unverified: never present them as true for it. Never invent cheat codes, memory addresses or '
              'hidden-menu steps; if you do not know, say so and suggest what could be checked. Never tell the person to change a game file. Keep it short and plain.')

def ask(p, question, context, history=()):
    """One grounded question to the chosen model, through the same request point as everything else. Returns {answer, tokens_in, tokens_out, seconds, model}.
    Raises AskError with a plain-language message (never a key, never a raw traceback)."""
    if not str(question).strip(): raise AskError('Type a question first.')
    if not p.get('model'): raise AskError('No model is chosen for this provider. Open AI Providers, press "Find models", pick one and save.')
    msgs = [{'role': 'system', 'content': ASK_SYSTEM}]
    for h in list(history)[-4:]:   # the earlier turns of this conversation about this game, so a follow-up can refer back to them
        if isinstance(h, dict) and str(h.get('q', '')).strip() and str(h.get('a', '')).strip():
            msgs += [{'role': 'user', 'content': str(h['q']).strip()[:2000]}, {'role': 'assistant', 'content': str(h['a']).strip()[:3000]}]
    msgs.append({'role': 'user', 'content': context + '\n\nQuestion: ' + str(question).strip()[:2000]})
    t = time.time()
    try: r = chat(p, msgs, max_tokens=1200, temperature=0.4, timeout=240)
    except urllib.error.HTTPError as e:
        if e.code in (401, 403): raise AskError('The server refused the request (HTTP %d). It needs a key, or the key is wrong. Open AI Providers to check it.' % e.code)
        if e.code == 404: raise AskError('The server does not know this model or address (HTTP 404). Open AI Providers, press "Find models" and pick one that is listed.')
        raise AskError('The server answered with an error (HTTP %d %s).' % (e.code, e.reason))
    except urllib.error.URLError as e:
        raise AskError('Could not reach the model server at %s. Is it running? (%s)%s' % (p.get('base_url'), redact(str(e.reason), p)[:100], address_hint(p)))
    except (TimeoutError, OSError) as e:
        raise AskError('The model took too long to answer or the connection dropped (%s). A smaller model, or a shorter question, may help.' % redact(type(e).__name__, p))
    msg = (r.get('choices') or [{}])[0].get('message', {})
    text = (msg.get('content') or '').strip()
    if not text:
        raise AskError('The model returned an empty answer. Some models spend their whole budget thinking; try another model or ask again more simply.')
    u = r.get('usage') or {}
    return {'answer': text, 'tokens_in': u.get('prompt_tokens'), 'tokens_out': u.get('completion_tokens'), 'seconds': round(time.time() - t, 1), 'model': p['model']}
