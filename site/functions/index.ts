interface PagesContext {
  request: Request & { cf?: { country?: string } };
  next: () => Promise<Response>;
}

const LANG_COOKIE = 'rustxng_lang';
const BOT_RE =
  /bot|crawler|spider|slurp|bingpreview|facebookexternalhit|twitterbot|discordbot|slackbot|linkedinbot|whatsapp|telegrambot|applebot/i;

function readCookie(header: string | null, name: string): string | null {
  if (!header) return null;
  for (const part of header.split(';')) {
    const [k, ...rest] = part.trim().split('=');
    if (k === name) return decodeURIComponent(rest.join('='));
  }
  return null;
}

function redirectTo(url: string, setLang?: 'ja' | 'en'): Response {
  const headers = new Headers({
    Location: url,
    'Cache-Control': 'private, no-store',
    Vary: 'Cookie, Accept-Language',
  });
  if (setLang) {
    headers.set(
      'Set-Cookie',
      `${LANG_COOKIE}=${setLang}; Path=/; Max-Age=31536000; SameSite=Lax`,
    );
  }
  return new Response(null, { status: 302, headers });
}

export async function onRequestGet(context: PagesContext): Promise<Response> {
  const { request } = context;
  const url = new URL(request.url);

  const forced = url.searchParams.get('lang');
  if (forced === 'ja' || forced === 'en') {
    const target = forced === 'en' ? `${url.origin}/en/` : `${url.origin}/`;
    return redirectTo(target, forced);
  }

  const saved = readCookie(request.headers.get('Cookie'), LANG_COOKIE);
  if (saved === 'ja') return context.next();
  if (saved === 'en') return redirectTo(`${url.origin}/en/`);

  const ua = request.headers.get('User-Agent') || '';
  if (BOT_RE.test(ua)) return context.next();

  const country = request.cf?.country;
  if (country && country !== 'XX' && country !== 'T1') {
    if (country !== 'JP') return redirectTo(`${url.origin}/en/`);
    return context.next();
  }

  const acceptLang = (request.headers.get('Accept-Language') || '').toLowerCase();
  if (!acceptLang.includes('ja')) {
    return redirectTo(`${url.origin}/en/`);
  }

  return context.next();
}

export const onRequestHead = onRequestGet;
