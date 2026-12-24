import api;
import cursor;
import consumer;
import other;

fn main()->i32{
    var numbers=cursor.make(20,22);
    var sum=0;
    consumer.next_copy(numbers~) match {
        Option.Some(value)=>{sum+=value;},Option.None()=>{return 1;}
    };
    consumer.next_copy(numbers~) match {
        Option.Some(value)=>{sum+=value;},Option.None()=>{return 2;}
    };
    if sum!=42{return 3;}
    consumer.next_copy(numbers~) match {
        Option.None()=>{},Option.Some(_)=>{return 4;}
    };
    var tokens=other.make();
    consumer.next_copy(tokens~) match {
        Option.Some(value)=>{if other.number(value)!=7{return 5;}},
        Option.None()=>{return 6;}
    };
    consumer.next_copy(tokens~) match {
        Option.Some(value)=>{if other.number(value)!=11{return 7;}},
        Option.None()=>{return 8;}
    };
    consumer.next_copy(tokens~) match {
        Option.None()=>{},Option.Some(_)=>{return 9;}
    };
    return sum;
}
