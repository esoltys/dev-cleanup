# Issue Priority & Status

Priority (P1-P4) and Status (Todo/In Progress/Done/Parked) are fields on the "dev-cleanup" GitHub Project
(`gh project` number `15`, owner `esoltys`), never labels.

## Add an issue
```bash
gh project item-add 15 --owner esoltys --url <issue-url> --format json --jq .id
```
Capture the printed item id for `item-edit`.

## Read
`gh project item-list 15 --owner esoltys --format json --query "<filter>"` (returns 30 items unless
`--limit` is set; filter on GitHub's side rather than fetching everything).

## Set a value
```bash
gh project item-edit --project-id PVT_kwHOAAE3ZM4BxoyO --id <item-id> --field-id <field-id> --single-select-option-id <option-id>
```

**Priority** field id `PVTSSF_lAHOAAE3ZM4BxoyOzhvgAdQ`:
- P1 `89eea1e7`
- P2 `145b89a5`
- P3 `3c790d36`
- P4 `1db7b067`

**Status** field id `PVTSSF_lAHOAAE3ZM4BxoyOzhvgAcg`:
- Todo `f75ad846`
- In Progress `47fc9ee4`
- Done `98236657`
- Parked `02ee74f6`

## Priority scheme
Every bug and feature gets a Priority when created; don't default to P2 or P3.
- Bugs: **P1** critical, no workaround. **P2** severe, workaround exists. **P3** limited impact, one
  function. **P4** inconvenience or cosmetic.
- Features: **P1** foundational work others depend on. **P2** expected or often-used. **P3** power-user.
  **P4** speculative or large, revisit later.
- Epics take the Priority of their highest-priority sub-issue. Epic Status goes In Progress when any
  sub-issue starts and Done when the last sub-issue closes.
