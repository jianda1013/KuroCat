# AGENTS.md

Instructions for AI coding agents working in this repository.

## Pull requests: origin only, never upstream

This repo is a fork. It has two remotes:

| Remote     | Repo                    | Use                                  |
|------------|-------------------------|--------------------------------------|
| `origin`   | `jianda1013/KuroCat`    | **All pushes and pull requests.**    |
| `upstream` | `qianyiai/KuroCat`      | Read-only. Fetch from it, never push. |

Rules:

- Push branches to `origin` only: `git push -u origin <branch>`.
- Open pull requests against `origin` only, and always pass the repo explicitly:
  `gh pr create --repo jianda1013/KuroCat --base main ...`
  Plain `gh pr create` in a fork may default to the upstream repo, so never rely on the default.
- Never push to, open PRs on, or comment on issues in `qianyiai/KuroCat`, even if asked to "contribute upstream".
  If upstreaming seems useful, say so and let the maintainer do it.
- Pulling in upstream changes (`git fetch upstream`, then merge or rebase locally) is fine.
