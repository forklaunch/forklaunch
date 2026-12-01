---
title: "Voice Flows"
description: "Write the script of a phone call in your repo; ForkLaunch publishes it as a call flow only your app can run."
category: "Infrastructure"
---

## Overview

A **call flow** is the script of a phone call your app places: what the call says, which keys the person can press, and what happens after each one. You write it as a file in your repo. ForkLaunch publishes it into the platform's phone system (Amazon Connect) when you deploy, as a flow that only your app can start. You never open Amazon Connect, and you never handle a contact-flow id.

Say Dr. Chen's dental practice runs its booking app on ForkLaunch and wants to call patients the day before an appointment:

> "Hi Ana, this is a reminder of your appointment tomorrow at 3pm. Press 1 to confirm, or 2 to cancel."

If Ana presses 1, the app marks the appointment confirmed. If she presses 2, the front desk calls her back. If she does not answer, the app tries again later.

## 1. Write the flow

`.forklaunch/voice/appointment_reminder.yaml`:

```yaml
name: appointment_reminder
description: Reminds a patient of an appointment and asks them to confirm
inputs:
  patient_first_name: { type: string, maxLength: 40 }
  appointment_time: { type: string, maxLength: 40 }
limits:
  maxConcurrentCalls: 2
  monthlyMinutes: 300
steps:
  - say: "Hi {{patient_first_name}}, this is a reminder of your appointment at {{appointment_time}}."
  - ask:
      prompt: "Press 1 to confirm, or 2 to cancel."
      options: ["1", "2"]
      timeoutSeconds: 5
  - branch:
      on: keypress
      cases:
        "1":
          - set: { confirmed: "yes" }
          - say: "Thank you, see you then."
        "2":
          - set: { confirmed: "no" }
          - say: "We will call you to reschedule."
      default:
        - set: { confirmed: "no_answer" }
  - hangup: true
```

JSON works too (`appointment_reminder.json`). The file's `name` must be its own file name.

### Inputs

The values your app passes when it starts the call. Each one has a `type`:

| Type | Rules |
| :--- | :---- |
| `string` | `maxLength` 1 to 256 (default 256) |
| `number` | digits, optionally with a decimal part (`15`, `2.5`) |
| `enum` | one of `values` (1 to 50 of letters, digits, `_` or `-`) |

At most 20 inputs. Every input is required on every call, and the platform refuses an attribute the flow does not declare. Names starting with `fl_` are the platform's. Inputs end up in the phone system's call records, so pass names and times, never health details.

### Steps

| Step | What it does |
| :--- | :----------- |
| `say: "text"` | Reads the text aloud. `{{input}}` reads an input. |
| `ask: { prompt, options, timeoutSeconds }` | Reads the prompt and waits for one key: `options` are the keys it takes (`0`-`9`, `*`, `#`), `timeoutSeconds` 1 to 30 (default 5). |
| `branch: { on, cases, default }` | Goes one way or another: `on: keypress` uses the last `ask`'s key (each case must be one of its options), or `on: <input>` uses an input's value (an `enum` input's cases must be its values). `default` runs when nothing matches, including when nobody pressed a key. |
| `set: { name: "value" }` | Records a result your app receives when the call ends (up to 10 per step; `{{input}}` works here too). |
| `hangup: true` | Ends the call. It must be the last step of its list. A flow that runs out of steps hangs up too. |

At most 100 steps in all and branches 4 deep. Anything else (transferring the call, forwarding to a number, queues, recording switches, running code) is not a step: a flow can only talk to the person it called and hang up. If something goes wrong in the middle of a call, the call ends.

### Limits

`limits.maxConcurrentCalls` and `limits.monthlyMinutes` cap this flow alone. They apply inside your app's own voice budget, so they can only narrow it.

## 2. Check it

```bash
forklaunch voice flows validate                       # every file in .forklaunch/voice
forklaunch voice flows validate appointment_reminder
```

These are the platform's own rules, so a file that passes here is accepted at deploy. Each problem names its place in the file (`steps[2].branch.cases.3: '3' is not one of the ask's options`).

## 3. Declare it on the service that places the calls

```bash
forklaunch infra add api voice --flow appointment_reminder
```

On a service that already has `voice`, this only records the flow. Repeat `--flow` for several. The manifest keeps the list under the project's `[projects.resources]` as `voice_flows`. `forklaunch infra remove api voice --flow appointment_reminder` drops one flow; `forklaunch infra remove api voice` removes voice and its flows.

`forklaunch release create` carries each declared flow's content in the release (a missing or invalid file stops the release with the problems listed), and the next deploy publishes it. Publishing happens after the deploy finishes and never holds it up; a flow whose publish failed is retried on the next deploy, and an earlier version stays live meanwhile. A flow dropped from the release is deleted from the phone system.

## 4. Place a call

```ts
const voice = ci.resolve(tokens.VoiceClient);
const { callId } = await voice.startOutboundCall({
  to: '+15551230000',
  flow: 'appointment_reminder',
  attributes: { patient_first_name: 'Ana', appointment_time: 'tomorrow at 3pm' }
});
```

When the call ends, `api/platformEvents/voice.ts` receives `voice.call.ended` with what the flow `set`:

```ts
case 'voice.call.ended': {
  const { callId, results } = event.data as unknown as VoiceCallEndedEvent;
  if (results?.confirmed === 'yes') await appointments.confirm(callId);
  return;
}
```

## 5. See what is published

```bash
forklaunch voice flows list                      # declared here, and published per environment
forklaunch voice flows list --environment production
forklaunch voice flows list --local              # only what this repo declares
```

```
Published:
  ENVIRONMENT    FLOW                         STATUS         RELEASE    LAST PUBLISHED
  production     appointment_reminder         published      1.4.0      2026-12-01T10:00:00.000Z
  staging        survey                       failed (not live) -       never
      last publish: Amazon Connect CreateContactFlow: ...
```

## What the platform refuses at call time

| Status | Why |
| :----- | :-- |
| 400 | an attribute the flow does not declare, a missing input, a value of the wrong type or too long |
| 403 | the environment has no flows at all (voice is off) |
| 409 | the flow's first publish has not succeeded yet (the message says why) |
| 429 | the flow's own concurrent-call or monthly-minute limit, or the app's |

Another app's flow with the same name is never yours: every flow is looked up under the app environment that published it (for a managed product, under the product).

## Managed products

A managed product (a template) declares flows the same way. They are published once for the product when a version is published, and every instance of the product runs them; each instance's calls and minutes are counted on its own. A product's hand-set flow catalog (`voice.flows` in its settings) may name only its own published flows or the platform's standard ones.

## Related

- [Managed Gateway](/docs/infrastructure/managed-gateway.md) - the voice client, events and limits
- [infra](/docs/cli/infra.md) - `forklaunch infra add <service> voice --flow <name>`
