import protocol;
import library;

pub struct Item { data:Vec<u8>, tag:i64, }
pub struct Cursor { items:Vec<Item>, index:i64, }
pub struct Reply { data:Vec<u8>, tag:i64, }

impl protocol.LendingIterator for Cursor {
    type Item=Item;
    fn next<@a>(self:Self~a)->Option<Item^a> {
        if self.index>=self.items.len() {return Option.<Item^a>.None();}
        let index=self.index;
        self.index+=1;
        return Option.<Item^a>.Some(self.items.at(index));
    }
}
impl protocol.Tag for Cursor {
    fn tag(self:Self^)->i64 {return self.index;}
}
impl protocol.Duplicate for Item {
    fn duplicate(self:Self^)->Self {
        let data=Vec.new();
        if data.reserve(1) {data.push(self.data.as_slice()[0]);}
        return Item{data:data,tag:self.tag+1};
    }
    fn try_duplicate(self:Self^,fail:bool)->Self!protocol.Error {
        let data=Vec.new();
        if !data.reserve(1) {return .err(protocol.Error.Allocation);}
        data.push(self.data.as_slice()[0]);
        if fail {return .err(protocol.Error.Requested);}
        return Item{data:data,tag:self.tag+2};
    }
}

fn byte(item:Item^)->u8 {return item.data.as_slice()[0];}
fn consume(item:Item)->i64 {return item.tag;}
fn make_reply(item:Item^,count:i64)->Reply!protocol.Error {
    let data=Vec.new();
    if !data.reserve(1) {return .err(protocol.Error.Allocation);}
    data.push(byte(item));
    return Reply{data:data,tag:item.tag+count};
}
fn dispatch<F:Fn~(Item^)->Reply!protocol.Error>(handler:F~,item:Item^)->Reply!protocol.Error {
    return handler(item);
}
fn consume_reply(reply:Reply)->i64 {return reply.tag;}

fn consume_replies(replies:Vec<Reply>)->i64 {
    var total:i64=0;
    while replies.len()>0 {
        replies.pop() match {
            .err(_)=>{return -1;},
            .ok(reply)=>{total+=consume_reply(reply);}
        };
    }
    return total;
}

pub fn run()->i32 {
    let replies:Vec<Reply>=Vec.new();
    let items:Vec<Item>=Vec.new();
    if !items.reserve(2) {return 1;}
    let first=Vec.new();
    if !first.reserve(1) || !first.push(65u8) {return 2;}
    items.push(Item{data:first,tag:20});
    let second=Vec.new();
    if !second.reserve(1) || !second.push(66u8) {return 3;}
    items.push(Item{data:second,tag:22});
    var cursor=Cursor{items:items,index:0};
    var count:i64=0;
    var handler=move(item:Item^)->Reply!protocol.Error=>{
        count+=1;
        return make_reply(item,count);
    };
    library.next_tagged(cursor~,7) match {
        Option.None()=>{return 4;},
        Option.Some(original)=>{
            let copy:Item=original.duplicate();
            if copy.data.len()!=1 {return 10;}
            if copy.tag!=21 || byte(copy^)!=65u8 {return 11;}
            if consume(copy)!=21 {return 12;}
            let requested:Item!protocol.Error=original.try_duplicate(true);
            requested match {
                .ok(unexpected)=>{return 13;},
                .err(error)=>{error match {
                    protocol.Error.Requested()=>{},
                    protocol.Error.Allocation()=>{return 14;}
                }}
            };
            let completed:Item!protocol.Error=original.try_duplicate(false);
            completed match {
                .err(_)=>{return 15;},
                .ok(fresh)=>{
                    if fresh.data.len()!=1 {return 16;}
                    if fresh.tag!=22 || byte(fresh^)!=65u8 {return 17;}
                    if consume(fresh)!=22 {return 18;}
                }
            };
            dispatch(handler~,original) match {
                .err(_)=>{return 30;},
                .ok(reply)=>{
                    if reply.data.len()!=1 {return 31;}
                    if reply.tag!=21 || reply.data.as_slice()[0]!=65u8 {return 32;}
                    library.collect(replies,reply) match {
                        .err(returned)=>{
                            if returned.data.len()!=1 || returned.data.as_slice()[0]!=65u8 {return 55;}
                            if consume_reply(returned)!=21 {return 53;}
                            if consume_replies(replies)!=0 {return 57;}
                            return 50;
                        },
                        .ok(_)=>{}
                    };
                }
            };
            if original.tag!=20 || byte(original)!=65u8 {return 19;}
        }
    };
    library.next_tagged(cursor~,true) match {
        Option.None()=>{return 5;},
        Option.Some(original)=>{
            let copy:Item=original.duplicate();
            if copy.data.len()!=1 {return 20;}
            if copy.tag!=23 || byte(copy^)!=66u8 {return 21;}
            if consume(copy)!=23 {return 22;}
            let requested:Item!protocol.Error=original.try_duplicate(true);
            requested match {
                .ok(unexpected)=>{return 23;},
                .err(error)=>{error match {
                    protocol.Error.Requested()=>{},
                    protocol.Error.Allocation()=>{return 24;}
                }}
            };
            let completed:Item!protocol.Error=original.try_duplicate(false);
            completed match {
                .err(_)=>{return 25;},
                .ok(fresh)=>{
                    if fresh.data.len()!=1 {return 26;}
                    if fresh.tag!=24 || byte(fresh^)!=66u8 {return 27;}
                    if consume(fresh)!=24 {return 28;}
                }
            };
            dispatch(handler~,original) match {
                .err(_)=>{return 40;},
                .ok(reply)=>{
                    if reply.data.len()!=1 {return 41;}
                    if reply.tag!=24 || reply.data.as_slice()[0]!=66u8 {return 42;}
                    library.collect(replies,reply) match {
                        .err(returned)=>{
                            if returned.data.len()!=1 || returned.data.as_slice()[0]!=66u8 {return 56;}
                            if consume_reply(returned)!=24 {return 54;}
                            if consume_replies(replies)!=21 {return 58;}
                            return 51;
                        },
                        .ok(_)=>{}
                    };
                }
            };
            if original.tag!=22 || byte(original)!=66u8 {return 29;}
        }
    };
    library.next_tagged(cursor~,0usize) match {
        Option.Some(unexpected)=>{return 6;},
        Option.None()=>{}
    };
    if consume_replies(replies)!=45 {return 52;}
    return 0;
}
