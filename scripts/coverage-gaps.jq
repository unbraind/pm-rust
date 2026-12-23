# LLVM source spans are [start line, start column, end line, end column].
# File IDs in function records index that function's filenames array.
def uncovered_regions($data; $filename):
  [$data.functions[] as $function
   | $function.regions[]
   | select(.[7] == 0 and $function.filenames[.[5]] == $filename)]
  | group_by(.[0:4])
  | map(select((map(.[4]) | add) == 0) | .[0][0:4]);

# LLVM's summary cannot combine counters from separately compiled copies.
def incomplete_functions($data; $filename):
  [$data.functions[]
   | select(.filenames[0] == $filename)
   | (.regions | map(select(.[5] == 0 and .[7] == 0))) as $regions
   | select($regions | length > 0)
   | {
       start: $regions[0][0:2],
       name,
       regions: [$regions[] | select(.[4] == 0) | .[0:4]] | unique,
       branches: [.branches[]?
         | {span: .[0:4]} + (if .[4] == 0 then {side: "yes"} else empty end),
           {span: .[0:4]} + (if .[5] == 0 then {side: "no"} else empty end)] | unique
     }]
  | group_by(.start)
  | map(select(length > 1)
      | (min_by([(.regions + .branches | length), .name]) | del(.start)) as $best
      | select(($best.regions + $best.branches | length) > 0)
      | {line: .[0].start[0], column: .[0].start[1], copies: length, best_copy: $best});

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
  | incomplete_functions($data; $file.filename) as $incomplete
  | if $incomplete | length > 0 then . + {incomplete_functions: $incomplete} else . end
]
