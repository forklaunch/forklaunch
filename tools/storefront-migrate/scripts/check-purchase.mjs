#!/usr/bin/env node
/**
 * check-purchase — proves a migrated storefront can actually take money.
 *
 *   node check-purchase.mjs [--store http://localhost:4173] --db <DB_NAME>
 *                           --pg postgresql://<DB_USER>@<DB_HOST>:<DB_PORT>
 *   (or export the module's DB_NAME, DB_USER, DB_HOST, DB_PORT and omit both)
 *
 * check-wired.mjs proves the page is bridged to the module. This proves the
 * bridge carries a purchase all the way to `paid` and moves inventory. Every
 * assertion is checked against the database, never the page: a storefront will
 * happily render "thank you" for an order that never left `pending`.
 *
 * Covered, each one a failure seen while clicking by hand:
 *
 *   catalog is the module's       the storefront's own product JSON is still
 *                                 in the capture; reading it would pass while
 *                                 the module sat empty
 *   the trip to paid              order pending -> paid via webhook, and stock
 *                                 down by the quantity ordered, not by one
 *   decline holds inventory       a declined card must leave the order pending
 *                                 and stock untouched
 *   cart survives an unpaid       leaving payment and returning has to resume,
 *   checkout                      not strand the shopper with an empty bag
 *   redirect return is verified   the return trip must ask Stripe for the
 *                                 intent status, not believe redirect_status
 *                                 in an address bar the shopper controls
 *   the demo stays offline        a captured storefront carries the original
 *                                 site's ad stack; none of it may phone home
 *
 * Exits non-zero if any case fails.
 */
import { execFileSync } from 'node:child_process';
import { until, cardFrame, fillCard, pay } from './lib-gate.mjs';

const arg = (n, d) => { const i = process.argv.indexOf(n); return i >= 0 ? process.argv[i + 1] : d; };
const env = process.env;
// The store is wherever heroserve-fl.ts is serving (4173 unless --port said
// otherwise). The database is the module's own: pass --db/--pg, or export the
// module's DB_* variables (the values in its .env.local), and they are used.
const STORE = arg('--store', 'http://localhost:4173').replace(/\/$/, '');
const DB = arg('--db', env.DB_NAME);
const PGBASE = arg('--pg', env.DB_HOST ? `postgresql://${env.DB_USER || 'postgres'}@${env.DB_HOST}:${env.DB_PORT || 5432}` : undefined);
if (!DB || !PGBASE) {
  console.error('usage: node check-purchase.mjs [--store <url>] --db <DB_NAME> --pg postgresql://<DB_USER>@<DB_HOST>:<DB_PORT>');
  console.error('       (or export DB_NAME, DB_USER, DB_HOST, DB_PORT from the module\'s .env.local)');
  process.exit(2);
}
const PGURL = `${PGBASE}/${DB}`;

const results = [];
const check = (name, pass, detail = '') => results.push({ name, pass: !!pass, detail });
// Each query is bounded on its own: a stalled psql would otherwise block the
// polling loop, which can only check its deadline between calls. A timeout
// throws, and main().catch reports it as a harness failure (exit 2).
const sql = (q) => execFileSync('psql', [PGURL, '-tAc', q], { encoding: 'utf8', timeout: 15000 }).trim();
// A missing inventory row reads as null, never as zero stock: an expected
// stock of zero must not pass because the row disappeared.
const stockOf = (variantId) => {
  const v = sql(`select stock from inventory where variant_id='${variantId}';`);
  return v === '' || !Number.isFinite(Number(v)) ? null : Number(v);
};
const money = (c) => '$' + (c / 100).toFixed(2);

/** Poll until the webhook has had its chance to land. */
async function eventually(fn, timeoutMs = 30000, everyMs = 900) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    last = fn();
    if (last) return last;
    await new Promise((r) => setTimeout(r, everyMs));
  }
  return last;
}

/**
 * Submit a card payment. Frame discovery, field filling and the click itself
 * all live in lib-gate.mjs, which the merch-store gate shares — the click in
 * particular has to be dispatched on the element rather than through
 * page.click, or it silently lands nowhere and every later assertion blames
 * the payment instead of the click.
 */
async function payWithCard(page, number) {
  await fillCard(page, await cardFrame(page), number);
  await pay(page);
}

/** First product page the storefront links to; capture layouts vary. */
// Shopify links products as /products/<h>; Squarespace as /<collection>/p/<h>
// (flattened to /<collection>/p-<h>.html in a capture). A Squarespace home
// page often carries no product link at all, so the shop page is tried next.
const PRODUCT_LINK = /(^|\/)products\/|\/p\/[^/]+|\/p-[^/?#]+\.html(?:[?#]|$)/;
async function firstProductPath(page) {
  const find = () => page.evaluate((re) => {
    const a = [...document.querySelectorAll('a[href]')]
      .map((x) => x.getAttribute('href'))
      .find((h) => h && new RegExp(re).test(h) && !/^https?:/.test(h));
    return a ? (a.startsWith('/') ? a : '/' + a) : null;
  }, PRODUCT_LINK.source);
  await page.goto(STORE + '/', { waitUntil: 'load', timeout: 60000 });
  await page.waitForTimeout(3500);
  let p = await find();
  if (!p) {
    const r = await page.goto(STORE + '/shop', { waitUntil: 'load', timeout: 60000 }).catch(() => null);
    if (r && r.status() === 200) { await page.waitForTimeout(1500); p = await find(); }
  }
  return p;
}

async function addOne(page, path) {
  await page.goto(STORE + path, { waitUntil: 'load', timeout: 60000 });
  await page.waitForTimeout(3000);
  const clicked = await page.evaluate(() => {
    const b = document.querySelector('#fl-add, [data-add], button[name="add"], form[action*="/cart/add"] button, .sqs-add-to-cart-button');
    if (!b) return false;
    b.click();
    return true;
  });
  await page.waitForTimeout(3500);
  return clicked;
}

/**
 * Fill shipping and advance to the payment step. Returns the order id and
 * client secret from this checkout's own /__fl/order response, so every later
 * assertion is about the order this run created, not whichever pending order
 * happens to be newest in the database.
 */
async function toPayment(page) {
  await page.goto(STORE + '/__fl/checkout', { waitUntil: 'load', timeout: 60000 });
  await page.waitForTimeout(3000);
  await page.evaluate(() => {
    const set = (id, v) => { const e = document.getElementById(id); if (e) e.value = v; };
    set('name', 'Test Shopper'); set('line1', '1 Market St');
    set('city', 'San Francisco'); set('state', 'CA'); set('postalCode', '94105');
  });
  const response = page.waitForResponse(
    (r) => new URL(r.url()).pathname === '/__fl/order' && r.request().method() === 'POST',
    { timeout: 60000 }).catch(() => null);
  await page.click('#go');
  const res = await response;
  const body = res ? await res.json().catch(() => null) : null;
  await page.waitForTimeout(4000);
  return { orderId: body?.order?.id || '', clientSecret: body?.clientSecret || '' };
}

/** Pay, recording a failure instead of crashing when the card fields never mount. */
async function tryPay(page, number, name) {
  try { await payWithCard(page, number); return true; }
  catch (e) { check(name, false, e.message); return false; }
}

function report() {
  const failed = results.filter((r) => !r.pass);
  console.log(`\ncheck-purchase — ${STORE} (db ${DB})\n`);
  for (const r of results) {
    console.log(`  ${r.pass ? 'PASS' : 'FAIL'}  ${r.name}${r.detail ? '   (' + r.detail + ')' : ''}`);
  }
  console.log(`\n${results.length - failed.length}/${results.length} passed\n`);
  return failed.length ? 1 : 0;
}

async function main() {
  // Loaded here rather than at the top, so a missing Playwright install is
  // reported through main().catch as a harness failure (exit 2), not as a
  // module-loader error.
  const { chromium } = await import('playwright');
  const browser = await chromium.launch({ headless: true });
  const ctx = await browser.newContext();
  const page = await ctx.newPage();

  // Watched across the whole run: nothing may reach a third party.
  // Stripe and PayPal are deliberately allowed through the policy — a demo
  // that cannot reach the payment processor cannot take a payment. Everything
  // else reaching the network is the original site's ad stack leaking.
  // stripecdn and hcaptcha are Stripe's own: it serves the Payment Element's
  // assets from one and challenges suspicious payments with the other.
  const ALLOWED =
    /(^|\.)stripe\.(com|network)$|(^|\.)stripecdn\.com$|(^|\.)hcaptcha\.com$|(^|\.)paypal(objects)?\.com$/;
  // Every attempt counts, not only completed requests: a third party that
  // received a request which later failed was still contacted. The store's
  // own origin is matched exactly, not by a localhost prefix.
  const storeHost = new URL(STORE).host;
  const escaped = new Set();
  ctx.on('request', (r) => {
    const u = new URL(r.url());
    if (!/^(https?|wss?):$/.test(u.protocol)) return; // data:, blob:, about:
    if (u.host === storeHost || ALLOWED.test(u.hostname)) return;
    escaped.add(u.host);
  });

  try {
    const productPath = await firstProductPath(page);
    check('storefront links to a product page', !!productPath, productPath || 'none found');
    // Every later check needs a product to buy. Without one, report what was
    // found and fail (exit 1) rather than crash into a null navigation.
    if (!productPath) { await browser.close(); process.exit(report()); }

    // ---- the catalog behind the page is the module's ----------------------
    const dbProducts = Number(sql('select count(*) from product;') || 0);
    check('module holds the imported catalog', dbProducts > 0, `${dbProducts} products`);

    // ---- add to cart lands in the module ----------------------------------
    const added = await addOne(page, productPath);
    const cartLines = Number(sql('select coalesce(jsonb_array_length(items),0) from cart order by updated_at desc limit 1;') || 0);
    check('add to cart reaches the module', added && cartLines > 0, `${cartLines} line(s) server-side`);

    // ---- checkout creates a priced order ----------------------------------
    const first = await toPayment(page);
    const orderId = first.orderId &&
      sql(`select id from "order" where id='${first.orderId}' and status='pending';`);
    check('checkout created a pending order', !!orderId, (first.orderId || 'no order in the checkout response').slice(0, 8));
    if (orderId) {

      const totalCents = Number(sql(`select total_cents from "order" where id='${orderId}';`) || 0);
      const qty = Number(sql(`select (it->>'quantity') from "order" o cross join lateral jsonb_array_elements(o.items) it where o.id='${orderId}' limit 1;`) || 1);
      const variantId = sql(`select (it->>'variantId') from "order" o cross join lateral jsonb_array_elements(o.items) it where o.id='${orderId}' limit 1;`);
      const stockBefore = stockOf(variantId);
      check('the order is priced', totalCents > 0, money(totalCents));

      // ---- the cart is not consumed until the money arrives ------------------
      const survived = Number(sql('select coalesce(jsonb_array_length(items),0) from cart order by updated_at desc limit 1;') || 0);
      check('cart survives an unpaid checkout', survived > 0, `${survived} line(s) still held`);

      // ---- pay, and watch the whole chain -----------------------------------
      if (await tryPay(page, '4242424242424242', 'order pending -> paid via webhook')) {
      const paid = await eventually(() => sql(`select status from "order" where id='${orderId}';`) === 'paid');
      check('order pending -> paid via webhook', paid, sql(`select status from "order" where id='${orderId}';`));

      // `!= null` so an expected stock of zero still counts as landed.
      const landed = stockBefore == null ? null : await eventually(() => {
        const s = stockOf(variantId);
        return s != null && s === stockBefore - qty ? { s } : null;
      });
      check('worker decremented stock by the quantity ordered', stockBefore != null && landed?.s === stockBefore - qty,
        `${stockBefore ?? 'no inventory row'} -> ${stockOf(variantId) ?? 'no inventory row'} (ordered ${qty})`);
      }

    }
    // ---- a declined card must not move inventory ---------------------------
    await addOne(page, productPath);
    const second = await toPayment(page);
    const order2 = second.orderId && second.orderId !== orderId &&
      sql(`select id from "order" where id='${second.orderId}' and status='pending';`);
    check('checkout created a second pending order', !!order2,
      second.orderId ? (second.orderId === orderId ? 'reused the first order' : second.orderId.slice(0, 8)) : 'no order in the checkout response');
    if (order2) {
      const variant2 = sql(`select (it->>'variantId') from "order" o cross join lateral jsonb_array_elements(o.items) it where o.id='${order2}' limit 1;`);
      const stock2Before = stockOf(variant2);
      // A decline only counts once the page shows Stripe's decline error. A
      // payment that is still "Processing..." when time runs out is not a
      // decline, and its pending order would otherwise pass both checks.
      const declined = await tryPay(page, '4000000000009995', 'the decline card could be submitted') && await until(
        () => page.evaluate(() => ((document.getElementById('err') || {}).textContent || '').trim()),
        { timeout: 30000, every: 500, label: 'the decline message' });
      check('the card was declined', !!declined, declined || 'no decline message');
      if (declined) {
      const status2 = sql(`select status from "order" where id='${order2}';`);
      const stock2After = stockOf(variant2);
      check('declined card leaves the order pending', status2 === 'pending', status2);
      check('declined card does not move stock', stock2Before != null && stock2After === stock2Before,
        `${stock2Before ?? 'no inventory row'} -> ${stock2After ?? 'no inventory row'}`);
      }

      // ---- the redirect return trip is verified, not believed -----------------
      // Hand the page a real client secret for an order that was never paid,
      // with redirect_status=succeeded in the URL. Trusting the query string
      // would announce a payment that did not happen; asking Stripe does not.
      // The secret is the one this checkout's response carried. Only the
      // verified unpaid outcome passes: an unknown status or a lookup error
      // means the page could not prove anything.
      const clientSecret = second.clientSecret;
      if (clientSecret) {
        await page.goto(`${STORE}/__fl/checkout?fl_order=${order2}&redirect_status=succeeded&payment_intent_client_secret=${encodeURIComponent(clientSecret)}`,
          { waitUntil: 'load', timeout: 60000 });
        await page.waitForTimeout(6000);
        const shown = await page.evaluate(() => document.querySelector('.ok h1')?.textContent.trim() || '');
        const verified = /payment not completed/i.test(shown);
        const stillPending = sql(`select status from "order" where id='${order2}';`) === 'pending';
        check('redirect return does not trust the URL', verified && stillPending,
          `page said "${shown}", order is ${sql(`select status from "order" where id='${order2}';`)}`);
      } else {
        check('redirect return does not trust the URL', false, 'no client secret available to test with');
      }

    }
    // ---- nothing phoned home ----------------------------------------------
    check('the demo stayed offline', escaped.size === 0,
      escaped.size ? `contacted ${[...escaped].slice(0, 5).join(', ')}` : 'no request to an external host');
  } finally {
    await browser.close();
  }
  process.exit(report());
}

main().catch((e) => {
  console.error('check-purchase crashed:', e.message);
  process.exit(2);
});
