# LLVM source spans are [start line, start column, end line, end column].
# File IDs in function records index that function's filenames array.
def uncovered_regions($data; $filename):
  [$data.functions[] as $function
   | $function.regions[]
   | select(.[7] == 0 and $function.filenames[.[5]] == $filename)]
  | group_by(.[0:4])
  | map(select((map(.[4]) | add) == 0) | .[0][0:4]);

[
  .data[] as $data
  | $data.files[] as $file
  | select($file.summary.regions.notcovered > 0 or $file.summary.branches.notcovered > 0)
  | {
      file: ($file.filename | gsub("\\\\"; "/")),
      regions: uncovered_regions($data; $file.filename),
      branches: ([$file.branches[]?, $file.expansions[]?.branches[]?]
        | map(select(.[4] == 0 or .[5] == 0) | {span: .[0:4], yes: .[4], no: .[5]})
        | unique)
    }
]
