---
title: Authentication Commands
category: CLI
description: Learn how to authenticate with ForkLaunch services.
---

## Overview

Manage authentication with the ForkLaunch platform.

## Usage

### Login

Authenticate with your ForkLaunch account.

```bash
forklaunch login [options]
```

**Options:**
- `-t, --token <token>` - API token for headless authentication (for CI/CD). Can also be set via `FORKLAUNCH_API_TOKEN` environment variable.
- `--start` - Step 1 of a login without a terminal (for example from a coding agent): print a link to approve in the browser, then exit.
- `--finish` - Step 2: after approving the link, save the login.
- `--wait <seconds>` - With `--finish`, how long to wait for the approval before giving up (default 90).

**Interactive login (default):**

1. Opens browser to ForkLaunch login page
2. Handles OAuth authentication flow
3. Stores credentials locally in `~/.forklaunch/`
4. Confirms successful authentication

```bash
$ forklaunch login
Opening browser for authentication...
Successfully authenticated as user@example.com
```

**From a coding agent (Claude Code, Codex) or any run without a terminal:**

An agent has no terminal and only sees a command's output after it exits, so the one-step login above cannot show it the code in time. Log in in two steps instead. Nothing secret passes through the agent: it only sees the link and the short code you would type anyway.

```bash
# 1. Prints a link (and a short code) to approve in your browser, then exits
forklaunch login --start --account acme

# 2. After you approve in the browser: saves the login
forklaunch login --finish --account acme
```

`--finish` waits up to 90 seconds for the approval (`--wait <seconds>` to change it). If it is not approved yet, it exits with an error and keeps the request, so run `--finish` again once you have approved. If the link expired or was denied, start again with `--start`. The waiting request is kept per account, owner-only, under `~/.forklaunch/pending-login/`.

Running plain `forklaunch login` without a terminal fails at once and prints these two commands. `FORKLAUNCH_FORCE_DEVICE_LOGIN=1` runs the one-step flow anyway.

**Token-based login (CI/CD):**

```bash
# Pass token directly
forklaunch login --token <your-api-token>

# Or set via environment variable
export FORKLAUNCH_API_TOKEN=<your-api-token>
forklaunch login
```

### Logout

Terminate session and remove stored credentials.

```bash
forklaunch logout
```

**Actions:**

- Clears local tokens
- Confirms logout

```bash
$ forklaunch logout
Successfully logged out from ForkLaunch
```

### Whoami

Display current authentication token.

```bash
forklaunch whoami
```

```bash
$ forklaunch whoami
<current auth token>
```

When not authenticated:

```bash
$ forklaunch whoami
Not currently logged in to ForkLaunch
Run 'forklaunch login' to authenticate
```

### Multiple accounts

One machine can hold several logins, one per organization you work in. Each is stored under a name in `~/.forklaunch/accounts/`, and every command picks one:

1. `--account <name>` on the command
2. the `FORKLAUNCH_ACCOUNT` environment variable
3. the account bound to the application the command runs in
4. the default login

Only the default is machine-wide. The first three are per command, so two terminals (or two agents) can release for two organizations at the same time.

```bash
# Add a login without disturbing the ones already here
forklaunch login --account acme
forklaunch login --account acme --token <api-key>   # headless
forklaunch login --account acme --start             # from an agent: step 1
forklaunch login --account acme --finish            # step 2, after approving

# Keep the login you already had, under a name
forklaunch account save personal

# See what is on this machine
forklaunch account list

# Always use an account for one application, from any clone or worktree of it
cd ~/code/acme-api
forklaunch account bind acme

# Which login would a command run here use, and why?
forklaunch account current
forklaunch account current --json

# One-off
forklaunch release create --version 1.4.0 --account acme
FORKLAUNCH_ACCOUNT=acme forklaunch deploy create --release 1.4.0 --environment staging --region us-east-1

# Change the default, or forget an account
forklaunch account use acme
forklaunch account remove acme
```

A binding is keyed by the application id in `.forklaunch/manifest.toml` and stored on your machine only, so it is never committed and each teammate chooses their own account names.

**Projects that pin an older CLI.** When `cli_version` in the manifest names a release from before accounts existed, the CLI still runs that release as the account the command resolved to. That release can only read `~/.forklaunch/token`, so the CLI points that path at the account while the command runs and puts it back afterwards. The one cost: for such projects, commands for *different* accounts run one at a time (the second waits and says so); commands for the same account, and everything in projects on a current `cli_version`, run concurrently.

Each pinned version is cached at `~/.forklaunch/bin/forklaunch-<version>` and no longer replaces the `forklaunch` you installed.

## Workflow

```bash
# Check current session
forklaunch whoami

# Authenticate if needed
forklaunch login

# Use authenticated commands
forklaunch release create --version 1.0.0
forklaunch deploy create --release 1.0.0 --environment staging --region us-east-1

# Logout when done (optional)
forklaunch logout
```

## Troubleshooting

**Error: Browser doesn't open automatically**:

- Copy the URL shown in the terminal and open it manually

**Error: "Authentication failed" error**:

1. Check your internet connection
2. Verify your credentials
3. Try logging out and logging in again

**Error: "Token expired" error**:

- Run `forklaunch login` to refresh your session

**Error: Commands say "not authenticated" after login**:

1. Run `forklaunch whoami` to check status
2. If still not authenticated, try `forklaunch logout` then `forklaunch login`

**Error: Need to switch accounts**:
**Solution**:

1. `forklaunch logout`
2. `forklaunch login` (authenticate with different account)

**Error: "Cannot write credentials" error**:

- Check that the ForkLaunch config directory is writable `~/.forklaunch/`

## Security Best Practices

**Shared Computers:**

- Always run `forklaunch logout` when finished
- Don't save credentials in browser if prompted
- Consider using incognito/private browsing mode

**Token Management:**

- Tokens are stored securely on your local machine
- Never share authentication tokens with others
- Regularly check `forklaunch whoami` to verify session status

**Enterprise Environments:**

- Follow your organization's authentication policies
- Use appropriate 2FA methods when required
- Contact your admin if experiencing SSO issues

## Related Commands

- [`forklaunch init`](./init) - Initialize projects (requires authentication)
- [`forklaunch integrate`](./integrate) - Link with platform (requires authentication)

## Related Documentation

- **[Getting Started](../getting-started)** - Initial setup and verification
- **[CLI Overview](../cli)** - Complete command reference
