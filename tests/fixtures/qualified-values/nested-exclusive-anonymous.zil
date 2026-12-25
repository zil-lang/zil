fn identity<T>(value:T)->T{return value;}
fn edit<@a,@b,@c>(first:i32~a,second:i32~b,third:i32~c){
 let tuple=identity::<((i32~a,i32~b),i32~c)>(((first,second),third));
 var (pair,last)=tuple;
 var (left,right)=pair;
 left.*+=1;
 right.*+=2;
 last.*+=3;
}
fn main()->i32{var first:i32=10;var second:i32=18;var third:i32=8;edit(first~,second~,third~);return first+second+third-42;}
