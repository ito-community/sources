// Synthetic bundle shapes: comments, strings, templates and duplicate specifier spellings.
const deps = ["main-x1-AAAA.js", "apicore-x1-BBBB.js", "./apicore-x1-BBBB.js"];
const note = `apicore-ignored import{n}from'x'`;
/* "apicore-x1-CCCC.js" inside a comment is not a candidate */
