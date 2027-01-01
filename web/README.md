# Software Factory web UI

Vue 3, TypeScript, Vite, Tailwind and shadcn-vue.

```bash
npm ci
npm run dev     # http://localhost:5173, proxies /api to the server on SF_PORT (default 7171)
npm run build   # type check and production build
```

UI text lives in `src/i18n/en.ts` and `src/i18n/tr.ts`. Add every new string to both files.
