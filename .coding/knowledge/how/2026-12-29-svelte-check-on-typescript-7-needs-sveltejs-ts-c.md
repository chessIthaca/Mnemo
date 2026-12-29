+++
title = "svelte-check on TypeScript 7 needs @sveltejs/ts-content-mapper registered in tsconfig.json"
created = "2026-12-29"
evidence = "15 planted errors gave the same 15 reports on TypeScript 6 and 7; on the merged tree two planted errors in a .svelte file were both reported"
sources = ["file:mnemo2/tsconfig.json", "file:mnemo2/package.json", "plan:a06b3872", "commit:f20442a0"]
commit = "43801a378de0e13388d5adb663fcbe06f5e5edc7"
+++

With `typescript` 7 installed, `npm run check --workspace mnemo2` stops with SvelteCheckTs7Error unless mnemo2/tsconfig.json lists `@sveltejs/ts-content-mapper` under `contentMappers` (a dev dependency, scoped to `src/**/*`). That is why Dependabot's bare typescript bump fails CI. Update typescript, svelte-check and the mapper together.

After such an update, prove the check still sees errors: plant one type error in a `.svelte` script and one in its markup and confirm both are reported. A clean run alone could also mean the Svelte files are no longer checked. The output should name the TypeScript version ("experimental TypeScript 7 support, with TypeScript 7.x").

svelte-check calls this support experimental and the mapper is a 0.x package; both are development tools and ship nothing to users.
