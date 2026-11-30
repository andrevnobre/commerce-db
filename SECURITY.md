# Security

commerce-db is early and not meant for production yet: it has no
authentication, and its server listens in plaintext. Those are known gaps,
on the roadmap, not vulnerabilities to report.

Anything else that would let one tenant read or change another's data,
lose acknowledged writes, or crash or stall the server from a request is
worth reporting. Please report it **privately**, through
[GitHub's private vulnerability reporting](https://github.com/andrevnobre/commerce-db/security/advisories/new),
not in a public issue. Include what you did, what happened, and the
commit you tested.

You will get a reply within a week. Fixes for confirmed issues are
released with an advisory crediting the reporter, unless you prefer
otherwise.
