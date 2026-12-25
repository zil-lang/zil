enum Failure { Bad, }
fn bad(parse: fn(i32) -> i32!Failure) -> i32!Failure {
    return 1 |> parse!;
}
