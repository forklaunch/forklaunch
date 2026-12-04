/**
 * ES256 signing keys and the JWKS (plan/IAM-BASE-FIPS-AUTH.md section 5).
 * Private keys are PKCS#8, stored field-encrypted (AES-256-GCM, compliance
 * `pci`). The current key is re-read from the database at most once a minute
 * so every instance follows a rotation.
 */
import { v4 as uuid } from 'uuid';
import { JWT_EXPIRES_IN_SECONDS } from './constants';
import { generateEs256KeyPair, signEs256, type JwtPayload } from './crypto/jwt';
import type { AuthStore, SigningKeyRow } from './store';

const CURRENT_KEY_TTL_MS = 60_000;
/** A retired key stays published until every token it signed has expired. */
const RETIRED_KEY_PUBLISHED_MS = (JWT_EXPIRES_IN_SECONDS + 60) * 1000;

export class SigningKeys {
  private current?: { key: SigningKeyRow; loadedAt: number };
  private creating?: Promise<SigningKeyRow>;

  private async currentKey(store: AuthStore): Promise<SigningKeyRow> {
    if (this.current && Date.now() - this.current.loadedAt < CURRENT_KEY_TTL_MS)
      return this.current.key;
    const keys = await store.listSigningKeys();
    const active = keys.find(
      (k) => !k.retiredAt && k.privateKey && k.alg === 'ES256'
    );
    if (active) {
      this.current = { key: active, loadedAt: Date.now() };
      return active;
    }
    this.creating ??= this.mint(store).finally(() => {
      this.creating = undefined;
    });
    return this.creating;
  }

  private async mint(store: AuthStore): Promise<SigningKeyRow> {
    const { privateKeyPem, publicJwk } = generateEs256KeyPair();
    const key: SigningKeyRow = {
      id: uuid(),
      alg: 'ES256',
      crv: 'P-256',
      publicJwk: { ...publicJwk },
      privateKey: privateKeyPem,
      createdAt: new Date(),
      retiredAt: null,
      expiresAt: null
    };
    await store.createSigningKey(key);
    this.current = { key, loadedAt: Date.now() };
    return key;
  }

  async sign(store: AuthStore, payload: JwtPayload): Promise<string> {
    const key = await this.currentKey(store);
    return signEs256(payload, key.id, key.privateKey as string);
  }

  /** Mints a new key and retires the others; they stay published for 15+ min. */
  async rotate(store: AuthStore): Promise<string> {
    const key = await this.mint(store);
    const now = new Date();
    await store.retireSigningKeys(
      key.id,
      now,
      new Date(now.getTime() + RETIRED_KEY_PUBLISHED_MS)
    );
    return key.id;
  }

  /** Public keys: the current key first, then retired keys still in their window. */
  async jwks(store: AuthStore): Promise<{ keys: Record<string, unknown>[] }> {
    await this.currentKey(store);
    const now = Date.now();
    const keys = (await store.listSigningKeys()).filter(
      (k) => !k.expiresAt || k.expiresAt.getTime() > now
    );
    keys.sort((a, b) => {
      const aActive = a.retiredAt ? 1 : 0;
      const bActive = b.retiredAt ? 1 : 0;
      return aActive - bActive || b.createdAt.getTime() - a.createdAt.getTime();
    });
    return {
      keys: keys.map((k) => {
        const { kty, crv, x, y, n, e } = k.publicJwk as Record<string, unknown>;
        const jwk: Record<string, unknown> = { kty };
        for (const [name, value] of Object.entries({ crv, x, y, n, e }))
          if (value !== undefined) jwk[name] = value;
        return { ...jwk, alg: k.alg, kid: k.id };
      })
    };
  }
}
