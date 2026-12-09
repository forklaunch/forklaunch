# From clone to a store that takes money

The skill gives you the front half: a faithful, browsable clone of a Shopify
or Squarespace storefront. This is the whole path from there to a store running on ForkLaunch
with real cart, checkout and payment. Six steps. Each says what you type and
what you get.

Read this after `MANUAL.md`. Nothing here is needed to show a client their
clone; all of it is needed before that clone can sell anything.

## 0. What you have after the clone

`node scripts/bin/migrate.mjs https://www.the-store.com --clean --no-serve`
leaves, in `scripts/output/the-store.com/`:

| File | What it is |
|---|---|
| `site/` | the clone: pages, images, fonts, scripts, all local |
| `manifest.json` | the handoff record ForkLaunch reads: pages, catalog summary, limits |
| `features.json` | the verification report |
| `../../catalog/data/the-store-com/normalized.json` | the catalog: products, variants, prices, images, in the module's import shape |

The clone's cart already works offline (add, change, remove, subtotal). Its
checkout stops at a page that says so. That is the seam everything below fills.

## 1. Stand up a ForkLaunch app with the ecommerce module

```bash
# Two paths every later step uses, so each block runs from wherever you are.
SKILL=/path/to/forklaunch/tools/storefront-migrate   # this directory
forklaunch init application my-store -m ecommerce-stripe
APP=$PWD/my-store
cd "$APP"
```

Then follow the ecommerce skill that ships with the CLI (it is in your skills
pack after `forklaunch init`): Postgres and Redis up, `.env.local` filled in,
`pnpm build`, migrations, `pnpm dev` **and** `pnpm dev:worker` in a second
terminal. Note from `.env.local`: the module's port (`PORT`) and
`HMAC_SECRET_KEY`. You will need both twice below. A blank agent with only the
skill docs gets through this step on its own.

## 2. Import the catalog into the module

The module secret is read from `HMAC_SECRET_KEY` in the environment and is
refused on the command line, where a process listing would show it. The
module's `.env.local` already holds it, with the `DB_*` values the purchase
gate needs, so export that file first, once, in the shell you run steps 2 and
3 from:

```bash
set -a; source "$APP/src/modules/ecommerce/.env.local"; set +a
cd "$SKILL/scripts/catalog"
bun cli.ts import data/the-store-com/normalized.json http://localhost:<PORT>
```

Pulled catalogs always land in `scripts/catalog/data/<shop-domain-with-dashes>/`,
whichever directory you run `cli.ts` from.

Every product and variant lands in the module with `initialStock` set, so it is
sellable. `externalId` on each variant is the source platform's variant id (Shopify's,
or Squarespace's); that is how the clone's add-to-cart buttons map onto the
module's variants in step 3.

For a Squarespace store there is no `/products.json`; pull the catalog from
the store's own JSON first, then import the same way:

```bash
node pull-squarespace.mjs https://www.the-store.com /shop
bun cli.ts import data/the-store-com/normalized.json http://localhost:<PORT>
```

Done on graza.co (79 products), gorillamind.com (51) and, for Squarespace,
swaticouture.com (379 products).

## 3. Serve the clone against the module

```bash
cd "$SKILL/scripts"   # same shell as step 2, so HMAC_SECRET_KEY is still exported
STRIPE_PUBLISHABLE_KEY=<pk_...> bun catalog/heroserve-fl.ts output/the-store.com/site 4173 http://localhost:<PORT>
```

Open http://localhost:4173. The server listens on 127.0.0.1 only; set
`FL_HOST=0.0.0.0` to reach it from another machine, knowingly. This is the same server the verification used, now
with a backend. What each action on the page does:

| On the clone | Hits the module |
|---|---|
| Add to cart | `POST /cart` (first time) then `POST /cart/items` |
| Cart drawer / cart page | `GET /cart/{id}` presented in Shopify's `cart.js` shape, so the theme draws it |
| Checkout | `POST /checkout` → order + Stripe PaymentIntent |
| Pay | Stripe Payment Element in the browser (needs the `pk_…` key above), confirmed by webhook |
| Order status | `GET /order/{id}` |
| A product the crawl never captured | `GET /product/handle/{handle}` renders a page from the catalog |

The HMAC secret never reaches the browser: heroserve signs every module call
server-side. Set `PAYPAL_CLIENT_ID` for the PayPal button.

Prove it before anyone looks. Two gates, run from `tools/storefront-migrate/scripts`
with the module, its worker and `stripe listen` (step 5) all running:

```bash
node check-wired.mjs http://localhost:4173
node check-purchase.mjs --store http://localhost:4173 --db <DB_NAME> --pg postgresql://<DB_USER>@localhost:<DB_PORT>
```

`check-wired` (10 checks) proves the served pages drive the module: shim
running, add to cart lands server-side, no dead links, checkout collects an
address. `check-purchase` (13 checks) proves a purchase goes all the way:
pending order, test card to `paid` by webhook, stock down by the quantity
ordered, a declined card leaving both untouched, and nothing on the page
phoning a third party. It reads the module's database directly, never the
page, so give it the `DB_NAME`, `DB_USER`, `DB_HOST` and `DB_PORT` from the
module's `.env.local` — as the flags above, or exported, in which case both
flags can be omitted. Both gates exit non-zero on any failed check, and a
store is not ready to show until both pass.

Proven with real Stripe test payments: graza.co, gorillamind.com and the
Squarespace clone of swaticouture.com each pass all 13 `check-purchase` checks
— including a declined card leaving stock untouched and the return URL
verified with Stripe rather than trusted — the Squarespace one through its own
theme's Add to Cart button. PayPal checkout runs through this server too: with
`PAYPAL_CLIENT_ID` set it offers the PayPal button, hands the module's PayPal
order to it, and waits for the module to mark the order paid. That last part
needs PayPal's webhook set up (step 5); without it an approved PayPal payment
stays pending. The 13 checks above use Stripe only.

## 4. Register the clone as a ForkLaunch project

Run this from inside the ForkLaunch app from step 1:

```bash
cd "$APP"
forklaunch init module storefront --from "$SKILL/scripts/output/the-store.com/manifest.json"
```

`--from` takes the path to the `manifest.json` written beside `site/`; it
refuses a URL. The command has been in the CLI since 1.9.0. Add `--dryrun` to
see what it would add first. `references/manifest-schema.md` says exactly what
it reads.

## 5. Payments and webhooks for real

Stripe: put the account's secret key and the webhook signing secret in the
module's `.env.local` before it starts. Locally, forward Stripe's events to the
module and use the signing secret it prints:

```bash
stripe listen --forward-to localhost:<PORT>/webhook/stripe
```

The module rejects every webhook, and no order ever reaches `paid`, if that
secret and `STRIPE_WEBHOOK_SECRET` in `.env.local` differ. PayPal: one webhook URL per app, publicly reachable, so
locally that means a tunnel. Details and the traps are in the ecommerce skill's
"Critical Rules".

## 6. Deploy

`forklaunch deploy create` provisions the app. The clone's server (heroserve)
is a dev server today: it reads the secret from `HMAC_SECRET_KEY` in the
environment and refuses it as an argument, but has no TLS. Giving it a
production home, with TLS and a real domain, is the next piece of work.

## What still will not come across

Reviews, loyalty, subscriptions and chat widgets live in their vendors'
systems; the clone shows their captured markup and marks them as policy in the
report. Refunds have no endpoint in the module yet. Automatic discounts are not
in the public catalog feed, so prices import at list.
