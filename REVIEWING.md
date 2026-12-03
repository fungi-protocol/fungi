# Reviewing

See [Reviewing code](https://bitcoincore.academy/reviewing.html).

## Pull requests

- Review commit by commit. Review and merge a stack bottom up.
- Only post LLM-generated review you understand, and label it (e.g.
  "Reviewed with Claude").

## Responding to review

- Address review by amending (`jj edit`) and force-pushing (or just `jj git
  push`). Range-diffs are posted in the comments, so pushing fixup commits to
  be squashed before merging is not necessary in order for reviewers to keep
  track of what has changed.

## oakagent

- `oakagent` automatically reviews pull requests.
- Its comments are suggestions. The pull request's author decides whether to
  take them.
- A 👍 or 👎 tells it whether the comment was useful.
- Mention `@oakagent` to give feedback on the reviewer.
