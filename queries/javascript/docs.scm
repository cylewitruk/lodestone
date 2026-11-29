; File docs: a top-level JSDoc block tagged as describing the file or module.
((program
  (comment) @doc)
  (#match? @doc "@(fileoverview|file|overview|module|packageDocumentation)\\b")
  (#strip! @doc "^\\s*/\\*\\*?\\s?|\\s*\\*/\\s*$|^\\s*\\*\\s?"))
