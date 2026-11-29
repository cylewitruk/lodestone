; Package doc: the comment directly above the package clause, without a blank line between.
(source_file
  (comment)+ @doc
  .
  (package_clause) @_package
  (#select-adjacent! @doc @_package)
  (#strip! @doc "^\\s*//\\s?|^\\s*/\\*+\\s?|\\s*\\*+/\\s*$|^\\s*\\*\\s?"))
