// Everyday App: Graph dependency analyzer (topological order, depth levels,
// transitive dependency closure, shortest path, and exact cycle detection).
// Usage:
//   graph-dependency-analyzer                              (built-in DAG sample)
//   graph-dependency-analyzer <spec_file> [from] [to]      (analyze file spec)
import analysis;
import graph;
import std.env;
import std.fs;
import std.io;

fn print_node_list(g: graph.DepGraph^, ids: Vec<i64>^, sep: [u8]^) -> ()!io.Error {
    var i: i64 = 0;
    while i < ids.len() {
        if i > 0 {
            io.print(sep)!;
        }
        let id = ids.at(i).*;
        io.print(graph.node_name(g, id))!;
        i += 1;
    }
    return ();
}

fn run_spec(raw: [u8]^, has_from: bool, from_name: [u8]^, has_to: bool, to_name: [u8]^) -> i32 {
    graph.parse_spec(raw) match {
        .err(_) => {
            io.eprintln("error: invalid graph specification") match {
                .ok(_) => {},
                .err(_) => {}
            };
            return 3;
        },
        .ok(g) => {
            analysis.analyze(g^) match {
                .err(_) => {
                    io.eprintln("error: graph analysis failed") match {
                        .ok(_) => {},
                        .err(_) => {}
                    };
                    return 3;
                },
                .ok(report) => {
                    if report.is_cyclic {
                        io.println("STATUS CYCLIC") match { .ok(_) => {}, .err(_) => { return 5; } };
                        io.print("CYCLE ") match { .ok(_) => {}, .err(_) => { return 5; } };
                        var ci: i64 = 0;
                        while ci < analysis.report_cycle_len(report^) {
                            if ci > 0 {
                                io.print(" -> ") match { .ok(_) => {}, .err(_) => { return 5; } };
                            }
                            let cid = analysis.report_cycle_at(report^, ci);
                            io.print(graph.node_name(g^, cid)) match { .ok(_) => {}, .err(_) => { return 5; } };
                            ci += 1;
                        }
                        io.println("") match { .ok(_) => {}, .err(_) => { return 5; } };
                        return 1;
                    }

                    io.println("STATUS ACYCLIC") match { .ok(_) => {}, .err(_) => { return 5; } };
                    io.print("NODES ") match { .ok(_) => {}, .err(_) => { return 5; } };
                    io.print_i64(graph.node_count(g^)) match { .ok(_) => {}, .err(_) => { return 5; } };
                    io.print(" EDGES ") match { .ok(_) => {}, .err(_) => { return 5; } };
                    io.println_i64(graph.edge_count(g^)) match { .ok(_) => {}, .err(_) => { return 5; } };

                    io.print("ORDER ") match { .ok(_) => {}, .err(_) => { return 5; } };
                    var oi: i64 = 0;
                    while oi < analysis.report_order_len(report^) {
                        if oi > 0 {
                            io.print(",") match { .ok(_) => {}, .err(_) => { return 5; } };
                        }
                        let oid = analysis.report_order_at(report^, oi);
                        io.print(graph.node_name(g^, oid)) match { .ok(_) => {}, .err(_) => { return 5; } };
                        oi += 1;
                    }
                    io.println("") match { .ok(_) => {}, .err(_) => { return 5; } };

                    io.print("LEVELS ") match { .ok(_) => {}, .err(_) => { return 5; } };
                    var i: i64 = 0;
                    while i < analysis.report_order_len(report^) {
                        if i > 0 {
                            io.print(",") match { .ok(_) => {}, .err(_) => { return 5; } };
                        }
                        let id = analysis.report_order_at(report^, i);
                        let lvl = analysis.report_level_at(report^, id);
                        io.print(graph.node_name(g^, id)) match { .ok(_) => {}, .err(_) => { return 5; } };
                        io.print("=") match { .ok(_) => {}, .err(_) => { return 5; } };
                        io.print_i64(lvl) match { .ok(_) => {}, .err(_) => { return 5; } };
                        i += 1;
                    }
                    io.println("") match { .ok(_) => {}, .err(_) => { return 5; } };

                    if has_from {
                        graph.find_node(g^, from_name) match {
                            Option.None() => {
                                io.eprintln("error: unknown query node") match {
                                    .ok(_) => {},
                                    .err(_) => {}
                                };
                                return 4;
                            },
                            Option.Some(from_id) => {
                                analysis.transitive_deps(g^, from_id) match {
                                    .err(_) => { return 5; },
                                    .ok(closure) => {
                                        io.print("CLOSURE ") match { .ok(_) => {}, .err(_) => { return 5; } };
                                        io.print(from_name) match { .ok(_) => {}, .err(_) => { return 5; } };
                                        io.print(" ") match { .ok(_) => {}, .err(_) => { return 5; } };
                                        if closure.len() == 0 {
                                            io.println("NONE") match { .ok(_) => {}, .err(_) => { return 5; } };
                                        } else {
                                            print_node_list(g^, closure^, ",") match {
                                                .ok(_) => {},
                                                .err(_) => { return 5; }
                                            };
                                            io.println("") match { .ok(_) => {}, .err(_) => { return 5; } };
                                        }
                                    }
                                };

                                if has_to {
                                    graph.find_node(g^, to_name) match {
                                        Option.None() => {
                                            io.eprintln("error: unknown target node") match {
                                                .ok(_) => {},
                                                .err(_) => {}
                                            };
                                            return 4;
                                        },
                                        Option.Some(to_id) => {
                                            analysis.shortest_path(g^, from_id, to_id) match {
                                                .err(_) => { return 5; },
                                                .ok(spath) => {
                                                    io.print("PATH ") match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    io.print(from_name) match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    io.print(" -> ") match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    io.print(to_name) match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    io.print(" ") match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    if spath.len() == 0 {
                                                        io.println("NONE") match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    } else {
                                                        print_node_list(g^, spath^, " -> ") match {
                                                            .ok(_) => {},
                                                            .err(_) => { return 5; }
                                                        };
                                                        io.println("") match { .ok(_) => {}, .err(_) => { return 5; } };
                                                    }
                                                }
                                            }
                                        }
                                    };
                                }
                            }
                        };
                    }

                    return 0;
                }
            }
        }
    };
}

fn main() -> i32 {
    let argc = env.arg_count();
    if argc <= 1 {
        let builtin = "# built-in workspace graph\nnode core\ndep net -> core\ndep tls -> core\ndep http -> net\ndep http -> tls\ndep app -> http\n";
        return run_spec(builtin, true, "app", true, "core");
    }

    env.arg(1) match {
        Option.None() => { return 2; },
        Option.Some(spec_path) => {
            fs.read_to_bytes(spec_path.as_slice()) match {
                .err(_) => {
                    io.eprintln("error: cannot read graph spec file") match {
                        .ok(_) => {},
                        .err(_) => {}
                    };
                    return 2;
                },
                .ok(raw) => {
                    if argc == 2 {
                        return run_spec(raw.as_slice(), false, "", false, "");
                    }
                    env.arg(2) match {
                        Option.None() => { return run_spec(raw.as_slice(), false, "", false, ""); },
                        Option.Some(from_arg) => {
                            if argc == 3 {
                                return run_spec(raw.as_slice(), true, from_arg.as_slice(), false, "");
                            }
                            env.arg(3) match {
                                Option.None() => {
                                    return run_spec(raw.as_slice(), true, from_arg.as_slice(), false, "");
                                },
                                Option.Some(to_arg) => {
                                    return run_spec(
                                        raw.as_slice(),
                                        true,
                                        from_arg.as_slice(),
                                        true,
                                        to_arg.as_slice()
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    };
}
