import portable;
import state;
import factory;
import collection;
fn main()->i32!(){
    let input=portable.read();
    if input<48||input>52{return 9;}
    let mode=input-48;
    let items=collection.seed(state.make(factory.active(1),factory.once(1),1,0));
    if items.len()!=1{portable.emit(70);return 1;}
    _ = collection.push(items,state.make(factory.active(2),factory.once(2),2,1));
    _ = collection.push(items,state.make(factory.active(3),factory.once(3),3,1));
    if items.len()!=3{return 8;}
    portable.emit(83);
    if mode==4{
        _ = collection.push(items,state.make(factory.active(4),factory.once(4),4,1));
        if items.len()!=3||items.capacity()!=3{return 8;}
        portable.emit(90);
        return 0;
    }
    var round=0;
    while round<mode{
        var index:i64=0;
        while index<items.len(){
            let slot=items.at_mut(index);
            let value=slot.active(1);
            if value<0{portable.emit(70);return 1;}
            if value!=slot.id*10+round+1{return 8;}
            index+=1;
        }
        portable.emit(46);
        round+=1;
    }
    if mode>0{
        let result=collection.erase(items,1)!;
        if result!=0{portable.emit(70);return result;}
        if items.len()!=2{return 8;}
        if items.at(0).id!=1||items.at(1).id!=3{return 8;}
        let relocated=items.at_mut(1);
        relocated.parent=0;
        if items.at(1).parent!=0{return 8;}
        portable.emit(68);
        if mode==3{portable.emit(69);return 0;}
        if mode==2{
            var selected=collection.pop(items)!;
            selected.active=factory.active(9);
            _ = collection.push(items,selected);
            portable.emit(82);
        }
        let first=items.at_mut(0).active(1);
        if first<0{portable.emit(70);return 1;}
        if first!=10+mode+1{return 8;}
        let last=items.at_mut(1).active(1);
        if last<0{portable.emit(70);return 1;}
        let expected=if mode==2{91}else{30+mode+1};
        if last!=expected{return 8;}
    }
    while items.len()>0{
        let value=collection.pop(items)!;
        let result=state.finish(value);
        if result!=0{return result;}
    }
    portable.emit(90);
    return 0;
}
