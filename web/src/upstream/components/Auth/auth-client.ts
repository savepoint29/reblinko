import { nativeClient } from '../../../upstream-api/client';
import { toUser } from '../../../upstream-api/conversions';
// import { Session } from './auth-context';
import { getBlinkoEndpoint } from '@/lib/blinkoEndpoint';
import { eventBus } from '@/lib/event';
import { RootStore } from '@/store';
import { UserStore } from '@/store/user';

let navigateFunction: ((path: string) => void) | null = null;

export function setNavigate(navigate: (path: string) => void) {
  navigateFunction = navigate;
}

export function navigate(path: string) {
  if (navigateFunction) {
    navigateFunction(path);
  } else {
    window.location.href = path;
  }
}

export interface TokenData {
  user?: {
    name?: string;
    email?: string;
    image?: string;
    id?: string;
    role?: string;
    nickname?: string;
  };
  token?: string;
  expires?: string;
  requiresTwoFactor?: boolean;
  challenge?: string;
  [key: string]: any;
}

const PENDING_2FA_KEY = 'blinko_pending_2fa';

export interface PendingTwoFactor {
  userId: string;
  challenge: string;
  expiresAtMillis?: number;
}

export function savePendingTwoFactor(pending: PendingTwoFactor | null) {
  try {
    if (!pending) {
      sessionStorage.removeItem(PENDING_2FA_KEY);
    } else {
      sessionStorage.setItem(PENDING_2FA_KEY, JSON.stringify(pending));
    }
  } catch {
    // Ignore storage quota / SSR errors.
  }
}

export function loadPendingTwoFactor(): PendingTwoFactor | null {
  try {
    const raw = sessionStorage.getItem(PENDING_2FA_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as PendingTwoFactor;
    if (!parsed?.challenge || !parsed?.userId) return null;
    if (parsed.expiresAtMillis && Date.now() >= parsed.expiresAtMillis) {
      sessionStorage.removeItem(PENDING_2FA_KEY);
      return null;
    }
    return parsed;
  } catch {
    return null;
  }
}

type SignInOptions = {
  redirect?: boolean;
  callbackUrl?: string;
  [key: string]: any;
};

type SignInResponse = {
  ok: boolean;
  error?: string;
  status: number;
  url?: string;
  requiresTwoFactor?: boolean;
  userId?: number;
  challenge?: string;
  token?: string;
};

/**
 * Get current token data
 */
export async function getTokenData(): Promise<TokenData | null> {
  try {
    const userStore = RootStore.Get(UserStore);
    const token = userStore.token;

    if (!token) {
      return null;
    }

    const data = await nativeClient().getProfile();
    const result = { user: toUser(data.user), token };
    userStore.tokenData.save(result);
    eventBus.emit('user:token', result);
    return result;
  } catch (error) {
    console.error('Failed to get token data:', error);
    return null;
  }
}

/**
 * Sign in function
 */
export async function signIn(
  provider: string,
  options: SignInOptions = {}
): Promise<SignInResponse | undefined> {
  try {
    if (provider === 'credentials') {
      const login = await nativeClient().login({
        name: options.username,
        password: options.password,
      });
      if (login.requires_two_factor && login.challenge) {
        const userId = String(login.user.id);
        savePendingTwoFactor({
          userId,
          challenge: login.challenge,
          expiresAtMillis: login.expires_at_millis ?? undefined,
        });
        eventBus.emit('user:showTwoFactor', {
          userId: Number(login.user.id),
          challenge: login.challenge,
        });

        return {
          ok: true,
          requiresTwoFactor: true,
          userId: Number(login.user.id),
          challenge: login.challenge,
          status: 200,
        };
      }

      savePendingTwoFactor(null);
      const data = {
        user: toUser(login.user),
        token: login.token,
        requiresTwoFactor: false,
      };
      eventBus.emit('user:token', data);

      if (options.redirect) {
        navigate(options.callbackUrl || '/');
        return undefined;
      }

      return {
        ok: true,
        status: 200,
        token: data.token,
      };
    }

    if (provider === 'two-factor' || provider === 'oauth-2fa') {
      const challenge = options.challenge || loadPendingTwoFactor()?.challenge || '';
      const code = String(options.twoFactorCode ?? options.code ?? '').trim();
      if (!challenge || !code) {
        return {
          ok: false,
          error: 'Missing two-factor challenge or verification code',
          status: 400,
        };
      }
      const verified = await nativeClient().verifyTwoFactor({ challenge, code });
      savePendingTwoFactor(null);
      const data = {
        user: toUser(verified.user),
        token: verified.token,
        requiresTwoFactor: false,
      };
      eventBus.emit('user:token', data);
      if (options.redirect) {
        navigate(options.callbackUrl || '/');
        return undefined;
      }
      return {
        ok: true,
        status: 200,
        token: data.token,
      };
    }

    return {
      ok: false,
      error: 'Unsupported provider',
      status: 400,
    };
  } catch (error) {
    console.error('SignIn error:', error);
    return {
      ok: false,
      error: error instanceof Error ? error.message : 'Unknown error',
      status: 500,
    };
  }
}

/**
 * Sign out function
 */
export async function signOut(options: { redirect?: boolean; callbackUrl?: string } = {}): Promise<{ url: string }> {
  try {
    savePendingTwoFactor(null);
    await nativeClient().logout();

    eventBus.emit('user:token', null);

    if (options.redirect) {
      navigate(options.callbackUrl || '/');
    }

    return { url: options.callbackUrl || '/' };
  } catch (error) {
    console.error('SignOut error:', error);
    return { url: options.callbackUrl || '/' };
  }
}