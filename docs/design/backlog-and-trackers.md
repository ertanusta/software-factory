# Backlog and trackers: design

Date: 2027-01-02. Status: approved. Step 1 is done, steps 2 and 3 are open.

## Purpose

Software Factory should be enough for someone without Jira or Trello, and should work together with them for
someone who has one. Today creating a job starts the analysis at once, so there is no place to note an idea. An
issue in a tracker can only be linked to an existing job; nothing is created there and nothing comes in by itself.

Goals:

- a Backlog where cards wait without an agent and without cost
- a choice per card: run analysis, run planning, share with a tracker
- cards created in Jira, Trello or Azure DevOps from Software Factory, with their status kept up to date
- items assigned to the user in those trackers arrive in the Backlog by themselves

Not in this design: several users, sign-in, sprints, time tracking, one card in several trackers, GitHub and
GitLab issues as a target (the same interface can take them later).

It counts as a failure if an agent starts without the user having allowed it, if the same card is created twice,
or if Software Factory and a tracker keep overwriting each other.

## Approaches

| | Adds | Cost |
|---|---|---|
| **A. Backlog as the first stage of a job (chosen)** | One list and one key per card | A card is always one job |
| B. Separate cards above jobs | One card can lead to several jobs | Two records with two states |
| C. Full tracker with people and sprints | Teams | Needs accounts and a shared server |

## 1. Backlog

- New stage `backlog` before `analysis`. The orchestrator never starts anything in it. It needs no slot.
- Only the title is required. Labels and free notes are new fields; kind, priority and criteria exist.
- **Start** moves the card to its first enabled stage. The request must be filled in by then.
- **Done by hand** closes a card without an agent. Such a job is not distilled into memory.
- The job screen gets a board view (one column per stage) next to the list, with search and a label filter.
  Dragging is possible only out of the Backlog and back into it; the other columns are moved by the agents.
- The new job dialog gets two buttons: **Add to backlog** and **Start now**.

## 2. Choices on a card

```
Title        Download orders as CSV
[x] Analysis    [x] Planning
[x] Share with  Jira · SHOP
```

- **Analysis off:** the description and criteria are used as the spec and the job starts in Planning. The planning
  agent can still ask questions.
- **Planning off:** the job gets one task, with the spec as its plan, and goes on to Development.
- Both choices can be changed until the stage starts. Approval settings between stages stay as they are.
- The defaults come from the project settings. Share is shown only if a tracker is connected.

Decided while building step 1:

- If an analysis ran and Planning is off, the two transitions are joined: one approval is asked if either of them
  is manual. With Analysis off, the user's own Start is the approval of the request.
- Turning a choice off while the job waits in that stage moves the job on at once. Planning can no longer be
  turned off when there are tasks.
- A job goes back to the Backlog only if nothing has run for it. Its generated spec and task are dropped and
  written again at the next start. A job done by hand can only go back to the Backlog.
- The API still starts a new job at once unless it is asked for the Backlog.
- The notes are private to the user. Jobs are sent without them; they have their own endpoint, which takes only
  requests from the UI.

## 3. Sharing with a tracker

Project settings hold, per tracker: the target project or board, the item type (Jira, Azure), whether **Share** is
ticked by default, and the status for each stage. A stage without a status changes nothing there.

- **Creating:** the card is saved here first, then created there with its title, description and criteria, and
  linked. The card shows both keys: `SF-21 · SHOP-143`.
- **Status:** each stage change sets the mapped status. Jira creates items in the first status of the workflow and
  only allows its defined transitions; if a move is not possible, the card says so and the job goes on.
- **End:** a comment with the short summary and the PR links.
- **Never sent:** chat, plans, agent output.
- Software Factory leads. A status changed in the tracker is shown on the card and does not move the job.
- Calls go through a stored queue with retries. A failure never holds a job; the card shows it with **Try again**.
  The description carries the card key, and a retry after an unclear answer looks for it before creating again.
- Tokens need write access. The connection check says if it is missing.

## 4. Items assigned to the user

The server runs on the user's machine and cannot be reached from outside, so there are no webhooks. It asks every
5 minutes, and on demand.

- "Me" is the account of the token: `currentUser()` in Jira, `@Me` in Azure DevOps, the card's members in Trello.
- Settings per tracker: on/off (default off), which statuses to take, and the defaults for Analysis and Planning.
  Someone whose tracker items already hold an analysis turns Analysis off there.
- New items go to the **Backlog**. A separate switch, off by default, starts them at once.
- When it is turned on, items already assigned are listed and the user ticks which ones to take.
- Every item is taken once. A card deleted here does not come back. If the item is reassigned or closed there, the
  card shows it and nothing else happens.
- Title and description come in; comments do not.

The text was written by someone else. It reaches agents marked as data, the job counts as tainted (no wiki pages,
its notes are marked), and a job that started by itself runs with the restricted permissions of external rounds.
The title and description can be read and changed in the Backlog before Start.

## Order of work

Each step can be released by itself.

1. Backlog stage, board, analysis and planning choices
2. Creating in a tracker, status mapping, closing comment
3. Assigned items

Tests: stage rules for every combination of the two choices, no agent in the Backlog, old job files, retry without
a second item, refused transitions, missing permission, an item taken only once, limits on imported text. The
provider calls run against the existing fake servers; a real account of each tracker is needed once before the
release of steps 2 and 3.
