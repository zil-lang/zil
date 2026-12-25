// Everyday App: Concurrent file batch processor with atomic output writes.
// Usage: file-batch-processor <input_dir> <output_dir>
import runner;
import std.env;
import std.io;

fn main() -> i32 {
    if env.arg_count() < 3 {
        io.eprintln("usage: file-batch-processor <input_dir> <output_dir>") match {
            .ok(_) => {},
            .err(_) => {}
        };
        return 2;
    }
    env.arg(1) match {
        Option.None() => { return 2; },
        Option.Some(in_dir) => {
            env.arg(2) match {
                Option.None() => { return 2; },
                Option.Some(out_dir) => {
                    runner.run_batch(in_dir.as_slice(), out_dir.as_slice()) match {
                        .ok(_) => { return 0; },
                        .err(err) => {
                            err match {
                                runner.BatchError.MissingInputDir() => {
                                    io.eprintln("error: missing or invalid input directory") match {
                                        .ok(_) => {},
                                        .err(_) => {}
                                    };
                                    return 3;
                                },
                                runner.BatchError.InvalidOutputDir() => {
                                    io.eprintln("error: cannot prepare output directory") match {
                                        .ok(_) => {},
                                        .err(_) => {}
                                    };
                                    return 4;
                                },
                                _ => {
                                    io.eprintln("error: batch processing failed") match {
                                        .ok(_) => {},
                                        .err(_) => {}
                                    };
                                    return 5;
                                }
                            }
                        }
                    }
                }
            }
        }
    };
}
