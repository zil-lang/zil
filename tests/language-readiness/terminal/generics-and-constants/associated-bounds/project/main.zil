import provider;
import consumer;

fn main()->i32{
    let box=provider.make(42);
    consumer.relay(box^) match {
        Option.Some(value)=>{return provider.number(value)-42;},
        Option.None()=>{return 1;}
    };
}
