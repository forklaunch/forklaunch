#!/usr/bin/env python3
"""Run the GitHub CI a new application is generated with, as GitHub would.

    python3 generated_ci.py typescript   # pnpm app and bun app: service + worker
    python3 generated_ci.py rust         # Rust app: service + worker
    python3 generated_ci.py modules      # pnpm apps with every blueprint module

Each application is created with default options, then committed the way
.github/BRANCH_PROTECTION.md tells its owner to (install and build once, commit
lockfiles and generated sources). Every job of its .github/workflows/ci.yml
then runs from a fresh clone, step by step and verbatim, with two exceptions:
`uses:` steps are provided by this machine (checkout is the fresh clone), and
the step that downloads the CLI release the manifest pins puts the CLI under
test on PATH instead. Its download URL is checked, not fetched.

For TypeScript it also proves the tenancy audit gates CI: a cross-tenant read
committed to the application fails the "Tenant isolation" step with the rule
and line, and removing it passes again.

The Docker job runs too: it builds each image and starts every process with
the PostgreSQL, Redis and migrations docker-compose.yaml gives it, then checks
health, OpenAPI and MCP. FORKLAUNCH_GENERATED_CI_DOCKER=0 skips it. The
`modules` applications skip it always: their compose files do not yet give the
module processes the settings they need to start (IAM_URL, the IAM runtime
auth binding, EMBEDDING_PROVIDER).

Set FORKLAUNCH_CLI to the CLI under test. FORKLAUNCH_KEEP_FIXTURE=1 keeps the apps.
"""
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

try:
    import yaml

    def load_yaml(path):
        return yaml.safe_load(path.read_text())
except ImportError:
    # GitHub's runners and macOS ship Ruby, whose standard library reads YAML.
    def load_yaml(path):
        return json.loads(subprocess.run(
            ['ruby', '-ryaml', '-rjson', '-e', 'puts JSON.dump(YAML.safe_load(File.read(ARGV[0])))', str(path)],
            check=True, capture_output=True, text=True).stdout)

language = sys.argv[1] if len(sys.argv) > 1 else 'typescript'
assert language in ('typescript', 'rust', 'modules'), language
cli = shlex.split(os.environ.get('FORKLAUNCH_CLI') or 'cargo run --release')
cli[0] = shutil.which(cli[0]) or str(Path(cli[0]).resolve())
root = Path(tempfile.mkdtemp(prefix=f'forklaunch-generated-ci-{language}-'))
env = {**os.environ, 'GIT_AUTHOR_NAME': 'ci', 'GIT_AUTHOR_EMAIL': 'ci@example.com',
       'GIT_COMMITTER_NAME': 'ci', 'GIT_COMMITTER_EMAIL': 'ci@example.com'}
# The generated application must be formatted as its CI checks it.
for variable in ('FORKLAUNCH_SKIP_FORMAT', 'RUSTUP_TOOLCHAIN'):
    env.pop(variable, None)
DOCKER = os.environ.get('FORKLAUNCH_GENERATED_CI_DOCKER', '1') == '1'
PINNED_CLI_URL = 'https://github.com/forklaunch/forklaunch/releases/download/cli-v${CLI_VERSION}/forklaunch-linux-x86_64'


def run(*command, cwd=root, check=True, capture=False):
    print('Running:', shlex.join(map(str, command)), flush=True)
    result = subprocess.run(list(map(str, command)), cwd=cwd, env=env, text=True,
                            stdout=subprocess.PIPE if capture else None,
                            stderr=subprocess.STDOUT if capture else None)
    if capture:
        sys.stdout.write(result.stdout)
    if check and result.returncode:
        raise SystemExit(f'{shlex.join(map(str, command))} exited {result.returncode}')
    return result


def forklaunch(*arguments, cwd=root):
    run(*cli, *arguments, cwd=cwd)


def workflow(app):
    return load_yaml(app / '.github/workflows/ci.yml')


def commit(app, message):
    run('git', 'add', '-A', cwd=app)
    run('git', 'commit', '-q', '--no-verify', '-m', message, cwd=app)


def first_commit(app, *build):
    """What BRANCH_PROTECTION.md asks for before the first push."""
    run('git', 'init', '-q', '-b', 'main', cwd=app)
    for directory, command in build:
        run(*command, cwd=app / directory)
    commit(app, 'Initial commit')


def cli_bin():
    """A `forklaunch` on PATH that runs the CLI under test."""
    directory = root / 'cli-bin'
    directory.mkdir(exist_ok=True)
    wrapper = directory / 'forklaunch'
    wrapper.write_text(f'#!/bin/sh\nexec {shlex.join(cli)} "$@"\n')
    wrapper.chmod(0o755)
    return directory


def run_job(app, job_id, stop_after=None):
    """Run one job from a fresh clone. Returns (failed step name or None, output)."""
    checkout = root / f'checkout-{app.name}-{job_id}'
    shutil.rmtree(checkout, ignore_errors=True)
    run('git', 'clone', '-q', app, checkout)
    job = workflow(checkout)['jobs'][job_id]
    runner_temp = root / f'runner-temp-{app.name}-{job_id}'
    shutil.rmtree(runner_temp, ignore_errors=True)
    runner_temp.mkdir()
    github_path = runner_temp / 'github_path'
    github_path.touch()
    step_env = {**env, 'RUNNER_TEMP': str(runner_temp), 'GITHUB_PATH': str(github_path), 'CI': 'true'}
    output = []
    for step in job['steps']:
        name = step.get('name') or step.get('uses') or step['run'].splitlines()[0]
        if 'uses' in step:
            action, wanted = step['uses'], step.get('with', {})
            tool = {'actions/setup-node': ('node', 'node-version'),
                    'oven-sh/setup-bun': ('bun', 'bun-version')}.get(action.split('@')[0])
            if tool:
                have = subprocess.run([tool[0], '--version'], capture_output=True, text=True).stdout.strip().lstrip('v')
                if not have.startswith(str(wanted[tool[1]])):
                    print(f'warning: {action} wants {tool[0]} {wanted[tool[1]]}; this machine has {have}', flush=True)
            print(f'\n=== {job_id}: {action} (provided by this machine)', flush=True)
            continue
        script = step['run']
        print(f'\n=== {job_id}: {name}\n{script.strip()}', flush=True)
        if 'CLI_VERSION=' in script:
            assert PINNED_CLI_URL in script, f'{name} no longer downloads the pinned release:\n{script}'
            assert '.forklaunch/manifest.toml' in script
            with github_path.open('a') as path:
                path.write(f'{cli_bin()}\n')
            print('(the CLI under test stands in for the pinned release)', flush=True)
            continue
        pinned_pnpm = re.fullmatch(r'npm install -g pnpm@(\S+)', script.strip())
        if pinned_pnpm and subprocess.run(['pnpm', '--version'], capture_output=True, text=True).stdout.strip() == pinned_pnpm.group(1):
            print(f'(pnpm {pinned_pnpm.group(1)} is already installed)', flush=True)
            continue
        extra = [line.strip() for line in github_path.read_text().splitlines() if line.strip()]
        step_env['PATH'] = os.pathsep.join(extra[::-1] + [env['PATH']])
        result = subprocess.run(['bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', script],
                                cwd=checkout / step.get('working-directory', '.'), env=step_env,
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        sys.stdout.write(result.stdout)
        output.append(result.stdout)
        if result.returncode:
            print(f'=== {job_id}: {name} FAILED ({result.returncode})', flush=True)
            return name, ''.join(output)
        if name == stop_after:
            break
    print(f'=== {job_id}: passed', flush=True)
    return None, ''.join(output)


def remove_images(app):
    """The images the Docker job built, so repeated runs do not fill the disk."""
    compose = load_yaml(app / 'docker-compose.yaml')
    images = sorted({service['image'] for service in compose.get('services', {}).values()
                     if service.get('build') and service.get('image')})
    if images:
        subprocess.run(['docker', 'image', 'rm', '--force', *images], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def run_jobs(app, expected_jobs, docker=True):
    jobs = list(workflow(app)['jobs'])
    assert jobs == expected_jobs, f'{app.name} ci.yml jobs {jobs} != {expected_jobs}'
    for job_id in jobs:
        if job_id == 'docker' and not (DOCKER and docker):
            print(f'\n=== {app.name}: docker job skipped', flush=True)
            continue
        try:
            failed, _ = run_job(app, job_id)
        finally:
            if job_id == 'docker':
                remove_images(app)
        assert failed is None, f'{app.name}: CI job {job_id} failed at "{failed}"'
        print(f'PASS {app.name}: CI job {job_id}', flush=True)


def step_names(app, job_id):
    return [step.get('name') or step.get('uses') or step['run'] for step in workflow(app)['jobs'][job_id]['steps']]


def typescript():
    apps = {'pnpm-app': ('node', 'prettier', 'pnpm'), 'bun-app': ('bun', 'biome', 'bun')}
    for name, (runtime, formatter, manager) in apps.items():
        app = root / name
        forklaunch('init', 'application', name, '-p', name, '-o', 'src/modules', '-d', 'postgresql',
                   '-f', formatter, '-l', 'oxlint', '-v', 'zod', '-F', 'express', '-r', runtime, '-t', 'vitest',
                   '-D', 'Generated CI', '-A', 'ForkLaunch', '-L', 'MIT')
        forklaunch('init', 'service', 'orders', '-d', 'postgresql', '-p', app / 'src/modules', '-D', 'Orders')
        forklaunch('init', 'worker', 'jobs', '-t', 'database', '-d', 'postgresql', '-p', app / 'src/modules', '-D', 'Jobs')

        manifest = (app / '.forklaunch/manifest.toml').read_text()
        assert '[compliance.tenancy]' in manifest and 'block = true' in manifest
        steps = step_names(app, 'typescript')
        assert 'Tenant isolation' in steps, steps
        assert steps.index('Tenant isolation') < steps.index('Install'), 'The audit runs before install'
        tenancy_step = workflow(app)['jobs']['typescript']['steps'][steps.index('Tenant isolation')]
        assert tenancy_step['run'].strip() == 'forklaunch compliance audit-tenancy'

        first_commit(app, ('src/modules', [manager, 'install']), ('src/modules', [manager, 'run', 'build']))
        run_jobs(app, ['typescript', 'docker'])

    # The audit fails CI on a cross-tenant read, with the rule and the line.
    app = root / 'pnpm-app'
    entity = app / 'src/modules/orders/persistence/entities/ordersRecord.entity.ts'
    source = entity.read_text()
    assert "    message: fp.string().compliance('none')," in source
    entity.write_text(source.replace("    message: fp.string().compliance('none'),",
                                     "    organizationId: fp.uuid().compliance('none'),\n    message: fp.string().compliance('none'),"))
    probe = app / 'src/modules/orders/domain/services/orderReports.ts'
    probe.write_text("""import { EntityManager, MikroORM } from '@mikro-orm/core';
import { OrdersRecord } from '../../persistence/entities/ordersRecord.entity';

export async function allOrganizationsOrders(orm: MikroORM) {
  return orm.em.fork().find(OrdersRecord, {});
}

export async function otherOrganizationsOrders(em: EntityManager, someoneElse: string) {
  return em.find(OrdersRecord, { organizationId: someoneElse }, { filters: { tenant: false } });
}
""")
    commit(app, 'Read other organizations\' orders')
    failed, output = run_job(app, 'typescript', stop_after='Tenant isolation')
    assert failed == 'Tenant isolation', f'a cross-tenant read failed "{failed}", not the tenancy audit'
    for finding in ('orders/domain/services/orderReports.ts:5 [unbound-orm-access]',
                    'orders/domain/services/orderReports.ts:9 [tenant-filter-off]'):
        assert finding in output, f'the audit did not report {finding}'
    print('PASS pnpm-app: a cross-tenant read fails the Tenant isolation step', flush=True)

    probe.unlink()
    commit(app, 'Remove the cross-tenant read')
    failed, _ = run_job(app, 'typescript', stop_after='Tenant isolation')
    assert failed is None, f'"{failed}" failed after the cross-tenant read was removed'
    print('PASS pnpm-app: Tenant isolation passes again once it is removed', flush=True)


# Blueprint modules that `init application -m` accepts, split where two cannot
# share an application (one IAM and one billing implementation each).
MODULE_APPS = {
    'base-modules': ['iam-base', 'billing-base', 'cac-base', 'mlse-base'],
    'stripe-modules': ['iam-better-auth', 'billing-stripe', 'ecommerce-stripe'],
}


def modules():
    for name, chosen in MODULE_APPS.items():
        app = root / name
        flags = [flag for module in chosen for flag in ('-m', module)]
        forklaunch('init', 'application', name, '-p', name, '-o', 'src/modules', '-d', 'postgresql',
                   '-f', 'prettier', '-l', 'oxlint', '-v', 'zod', '-F', 'express', '-r', 'node', '-t', 'vitest',
                   *flags, '-D', 'Generated CI', '-A', 'ForkLaunch', '-L', 'MIT')
        first_commit(app, ('src/modules', ['pnpm', 'install']), ('src/modules', ['pnpm', 'run', 'build']))
        run_jobs(app, ['typescript', 'docker'], docker=False)


def rust():
    app = root / 'rust-app'
    forklaunch('init', 'application', 'rust-app', '--language', 'rust', '-D', 'Generated CI',
               '-A', 'ForkLaunch', '-L', 'MIT', '--path', app)
    forklaunch('init', 'service', 'orders', '--language', 'rust', '--database', 'postgresql', '-d', 'postgresql', '-D', 'Orders', '--path', app)
    forklaunch('init', 'worker', 'jobs', '--language', 'rust', '-t', 'database', '-D', 'Jobs', '--path', app)
    # The tenancy audit reads Rust too: it runs first in the Rust job.
    assert step_names(app, 'rust')[1] == 'Install the forklaunch CLI this application pins'
    assert step_names(app, 'rust')[2] == 'Tenant isolation'

    first_commit(app, ('.', ['pnpm', 'install']), ('.', ['cargo', 'build', '--workspace']))
    # The Rust job runs `rustup default <toolchain>`; give this machine its own back.
    default = subprocess.run(['rustup', 'default'], capture_output=True, text=True).stdout.split()
    try:
        run_jobs(app, ['rust', 'typescript', 'docker'])
    finally:
        if default:
            subprocess.run(['rustup', 'default', default[0]], check=False)


try:
    {'typescript': typescript, 'rust': rust, 'modules': modules}[language]()
    print(f'PASS generated {language} application CI', flush=True)
finally:
    if os.environ.get('FORKLAUNCH_KEEP_FIXTURE'):
        print('Fixture retained:', root, flush=True)
    else:
        shutil.rmtree(root, ignore_errors=True)
