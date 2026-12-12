# Launch stages

A launch stage says whether you can depend on a feature in production. It is
separate from the [release channel](/releases/channels), which decides when you
receive updates, and from the version, which names what you installed.

Release notes label each launch with the stage and the product or feature it
covers. A product in General Availability can contain features in Preview.

## Preview

A Preview feature works end to end in a test environment, and its page
publishes how to get access and its known limitations. It can change or be
withdrawn. It has no service-level agreement (SLA) or support commitment unless
its page states one.

- **Private Preview**: taking part needs an invitation or approval.
- **Public Preview**: any eligible customer can try it directly.

Both carry the same commitment.

## General Availability

A feature in General Availability (GA) is open to all eligible customers and
supported in production under its published support terms and any SLA. A
feature can launch directly at GA.

## Deprecated

A deprecated feature still works, but it is going to be removed. Its notice
names what is affected, the shutdown date when it is known, and the migration
path when one exists.

## Roadmap labels

Planned and In progress describe roadmap work, not launches. A product can be
GA while one of its features is In progress.
