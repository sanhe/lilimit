# Rules for agents

## Pull requests

On 25 December 2026 the owner asked for a rule: «злівай аўтаматычна правераны PR у main».

- **Merge.** An agent merges its own pull request into `main` without asking once it is verified: every check passed on the current head commit, and every review finding is fixed or answered.
- **Repair.** Fix a failed check or a review finding at its cause in the same pull request, then wait for the checks again. Never weaken, skip or bypass a check to get a pass.
- **A check that never started.** GitHub sometimes finds no free macOS runner and cancels the job. That is not a pass. Run the job again.
- **How.** Use a merge commit, not a squash, so that release tags stay in the history of `main`. Never force-push.
- **Limits.** Another person's pull request and a public release still need the owner's word.
