# SQL Review

Check migrations and queries before they ship.

- Migrations must be reversible or explicitly marked one-way.
- Large tables need online-safe index builds.
- Every new query should use an index; show the plan for anything non-trivial.
