enum Failure { Bad, }
fn apply(parse: fn(i32) -> i32!Failure) -> i32!Failure {
    return (1 |> parse)!;
}
