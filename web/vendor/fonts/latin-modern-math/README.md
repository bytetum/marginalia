# Latin Modern Math

The typeface of formulas in the article reader (`math` in `web/app.css`): the OpenType maths version of TeX's Computer
Modern, so a formula looks the way LaTeX sets it on every device, also where the system has no maths font (Android).
The browser fetches it only on a page that shows a formula.

Upstream: GUST e-foundry, https://www.gust.org.pl/projects/e-foundry/lm-math (version 1.959). GUST Font License
(https://www.gust.org.pl/projects/e-foundry/licenses), which is the LaTeX Project Public License 1.3c with the request
that a changed font gets a new name; this file is unchanged.

- `latinmodern-math.woff2`: `latinmodern-math.otf` as WOFF2, copied from the `pulldown-latex` 0.8.0 crate (`font/`),
  the library that produces the MathML (src/math.rs).
