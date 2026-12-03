# Security policy

## Reporting a vulnerability

Report it privately through GitHub private vulnerability reporting on Secure-Vector/GovRun: open the repository's "Security" tab, then "Report a vulnerability". Do not open a public issue, and do not post details in a pull request, until a fix is released. There is no email address for reports.

Please include the GovRun version (`govrun --version`), your operating system, the steps to reproduce, and what you expected the safety floor or the gate to do.

Our goal is to acknowledge a report within 7 days.

## Supported versions

| Version | Supported |
|---|---|
| 0.1.x | Yes |
| Older | No |

## What counts as a vulnerability

Report anything that lets a model, or a tool call a model makes, do one of these:

- Get past the safety floor, or past a deny or an ask that the policy or your session settings set.
- Read a key or a secret, or send one out of the machine.
- Write outside the folders the agent has been granted, including through a link, a path spelling or a shell command.
- Change GovRun's own records: the audit log, the session files, the configuration, or the repository's `.govrun` policy folder.
- Leave the audit incomplete: a tool call that runs in enforce mode with no record of it.
- Widen the powers of a child agent beyond its parent's.

A report that needs a hostile person already running commands as your operating system account is out of scope (see the security model for the full list).

## What the safety floor guarantees

The floor is a short list of checks that every tool call passes before hooks, the app, the policy or your session settings see it. It runs in every mode, observe mode included, and it has no off switch.

It has two tiers:

- **Block.** The call is refused. Nothing lowers these: not the policy, not auto-approve, not your session settings. The categories are `audit-tamper`, `policy-tamper`, `secret-exfiltration`, `provider-host`, `child-escalation` and `self-control`.
- **Ask.** The call pauses until you answer. A repository can acknowledge most of these in its policy, and the acknowledgement is recorded. The categories are `privilege`, `attack-tools`, `persistence`, `destructive-outside`, `network-new-host`, `opaque-command` and `nested-agent`. The categories `opaque-command` and `nested-agent` can never be acknowledged.

The gate then decides in this order: floor, hooks, the SecureVector app (when it is connected), the policy rules, your session permissions, and finally allow. A hook can only tighten a decision. In enforce mode a tool call is refused when its first audit row cannot be written.

## What the safety floor does not guarantee

The floor matches the shapes of commands. An encoded or indirect command can pass it, for example `base64 -d | sh`, tricks with `$IFS`, `eval`, or a script that is written first and run second. The floor asks on a pipe into an interpreter, on `eval` or `sh -c` of only a variable, and on commands nested deeper than it reads. The shell guard and the workspace fence narrow the gap. GovRun does not claim to close it.

Observe mode, which is the default, records what a policy rule would have done but does not enforce policy rules. Only the floor stops a call in observe mode.

GovRun does not sandbox the programs it runs. A command you allow runs with your user's permissions.

The instructions given to the model are advice. The floor, not that text, is what stops a call.

Using GovRun is subject to the [acceptable use](docs/security-model.md#acceptable-use) terms.
