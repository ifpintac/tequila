// A STEP file's solids healed side by side, instead of one after another as
// they are read.
//
// OpenCASCADE heals each solid as soon as it has read it, then builds the
// products from the healed ones, then finds in the products the faces and
// solids that names, colours and layers were given to. Here the first pass
// over the file leaves every solid as it was read (Postponed::take); they are
// all healed at once; and the reader makes a second pass that finds each
// solid already there, healed, and only has the products to build.
//
// What passes from one to the other is the reader's own record of what each
// entity of the file became (Transfer_TransientProcess). Of the first pass's,
// the second is given everything but the products, in which there are solids
// to replace: those it makes again, by the code that made them the first
// time. The faces and edges in the record are exchanged for the healed ones
// by the function OpenCASCADE does it with after every solid. So the document
// comes out as it always did, and the names, colours and layers land where
// they always did.
//
// That holds only while no two solids have a face, an edge or a vertex in
// common, for then what healing one does to it would be the other's to start
// from. It is rare in a STEP file; one like that is read again, and healed as
// it is read.

#ifndef TEQUILA_OCCT_POSTPONED_HXX
#define TEQUILA_OCCT_POSTPONED_HXX

#include "healing.hxx"

#include <BRepLib.hxx>
#include <Interface_Static.hxx>
#include <STEPCAFControl_Reader.hxx>
#include <STEPControl_Reader.hxx>
#include <ShapeBuild.hxx>
#include <ShapeExtend.hxx>
#include <StepData_StepModel.hxx>
#include <StepRepr_MappedItem.hxx>
#include <StepRepr_RepresentationItem.hxx>
#include <TDocStd_Document.hxx>
#include <TransferBRep.hxx>
#include <TransferBRep_ShapeBinder.hxx>
#include <Transfer_TransientProcess.hxx>
#include <UnitsMethods_LengthUnit.hxx>
#include <XCAFDoc_DocumentTool.hxx>
#include <XSAlgo_ShapeProcessor.hxx>
#include <XSControl_TransferReader.hxx>
#include <XSControl_WorkSession.hxx>

#include <mutex>

namespace healing {

// How far along, from 0 to 1.
using Report = std::function<void(double)>;

class Reporter : public Message_ProgressIndicator
{
public:
  explicit Reporter(const Report& report) : myReport(report) {}
  void Show(const Message_ProgressScope&, const bool) override { myReport(GetPosition()); }

private:
  Report myReport;
};

// Whether any part of a shape is a part of another one too.
class Parts
{
public:
  // Whether no part of the shape is anyone's yet.
  bool unclaimed(const TopoDS_Shape& shape) const
  {
    if (myOwners.count(shape.TShape().get()) != 0)
    {
      return false;
    }
    for (TopoDS_Iterator part(shape, false, false); part.More(); part.Next())
    {
      if (!unclaimed(part.Value()))
      {
        return false;
      }
    }
    return true;
  }

  // Counts the shape's parts as its owner's. False when one of them is
  // someone else's already.
  bool claim(const TopoDS_Shape& shape, const size_t owner)
  {
    const auto place = myOwners.emplace(shape.TShape().get(), owner);
    if (!place.second)
    {
      return place.first->second == owner;
    }
    for (TopoDS_Iterator part(shape, false, false); part.More(); part.Next())
    {
      if (!claim(part.Value(), owner))
      {
        return false;
      }
    }
    return true;
  }

private:
  std::unordered_map<const TopoDS_TShape*, size_t> myOwners;
};

class Postponed
{
public:
  explicit Postponed(const Handle_<Transfer_TransientProcess>& process) : myProcess(process) {}

  // Called for each shape the reader is about to heal: true to leave it for
  // later. A lone face is healed there and then, being next to nothing, and
  // so are shapes that are meant to share faces.
  bool take(const Handle_<ShapeProcess_ShapeContext>& context)
  {
    const TopoDS_Shape shape = context->Result();
    const bool         later = shape.ShapeType() < TopAbs_FACE && !context->IsNonManifold();
    mySeparate               = mySeparate && (later ? myParts.claim(shape, myPatients.size()) : myParts.unclaimed(shape));
    if (!later)
    {
      return false;
    }
    myPlaces.emplace(shape.TShape().get(), myPatients.size());
    // Where the solid is a lone shell, the shell's own entry in the record
    // holds the same shape; it is one of those exchanged, not a product.
    for (; myRead < myProcess->NbMapped(); ++myRead)
    {
      const Handle_<Transfer_Binder> binder = myProcess->MapItem(myRead + 1);
      const TopoDS_Shape             made   = result(binder);
      if (!made.IsNull() && made.IsPartner(shape))
      {
        myWithin.insert(binder.get());
      }
    }
    myPatients.push_back({context, Foreseen()});
    myShapes.push_back(shape);
    return true;
  }

  bool separate() const { return mySeparate; }

  // Heals them all, the largest first: it is what the others wait for.
  void heal_all(const Report& report)
  {
    // Made the first time they are asked for, which is best not twice at once.
    ShapeExtend::Init();
    ShapeBuild::PlaneXOY();
    BRepLib::Plane();
    // The settings are kept under the step's name, which OpenCASCADE says for
    // it while it runs.
    for (const Patient& patient : myPatients)
    {
      patient.context->SetScope("FixShape");
    }
    foresee(myPatients);
    std::vector<std::pair<size_t, size_t>> order;
    double                                 total = 0.0;
    for (size_t i = 0; i < myShapes.size(); ++i)
    {
      ShapeSet faces;
      TopExp::MapShapes(myShapes[i], TopAbs_FACE, faces);
      order.emplace_back(faces.Extent(), i);
      total += faces.Extent();
    }
    std::stable_sort(order.begin(), order.end(), [](const auto& a, const auto& b) { return a.first > b.first; });
    std::mutex mutex;
    double     done = 0.0;
    crew::share(order.size(), [&](size_t i) {
      Patient&   patient = myPatients[order[i].second];
      double     mine    = 0.0;
      const auto advance = [&](double part) {
        std::lock_guard<std::mutex> lock(mutex);
        done += (part - mine) * static_cast<double>(order[i].first);
        mine = part;
        report(total > 0.0 ? done / total : 1.0);
      };
      try
      {
        Handle_<Reporter> reporter = new Reporter(advance);
        heal(patient, reporter->Start());
      }
      catch (const Standard_Failure&)
      {
        // OpenCASCADE too leaves such a shape as it was.
      }
      // Nobody asks for these again.
      Foreseen().swap(patient.foreseen);
      advance(1.0);
    });
  }

  // The record for the second pass, or nothing when it cannot be made out.
  Handle_<Transfer_TransientProcess> record()
  {
    Handle_<Transfer_TransientProcess> next = new Transfer_TransientProcess(myProcess->NbMapped());
    std::vector<std::pair<Handle_<Standard_Transient>, TopoDS_Shape>> healed;
    for (int i = 1; i <= myProcess->NbMapped(); ++i)
    {
      const Handle_<Standard_Transient> entity = myProcess->Mapped(i);
      const Handle_<Transfer_Binder>    binder = myProcess->MapItem(i);
      const TopoDS_Shape                made   = result(binder);
      if (binder.IsNull())
      {
        continue;
      }
      const auto place = made.IsNull() ? myPlaces.end() : myPlaces.find(made.TShape().get());
      if (place != myPlaces.end() && myWithin.count(binder.get()) == 0)
      {
        if (entity->IsKind(STANDARD_TYPE(StepRepr_RepresentationItem)) && !entity->IsKind(STANDARD_TYPE(StepRepr_MappedItem)))
        {
          const TopoDS_Shape after = myPatients[place->second].context->Result();
          if (!made.IsEqual(myShapes[place->second]) || after.IsNull())
          {
            return Handle_<Transfer_TransientProcess>();
          }
          healed.emplace_back(entity, after);
        }
      }
      else if (made.IsNull() || place != myPlaces.end() || !holds_one(made))
      {
        next->Bind(entity, binder);
      }
    }
    ShapeMap became;
    for (const Patient& patient : myPatients)
    {
      for (ShapeMap::Iterator part(patient.context->Map()); part.More(); part.Next())
      {
        became.Bind(part.Key(), part.Value());
      }
    }
    XSAlgo_ShapeProcessor::MergeShapeTransferInfo(next, became, 1, Handle_<ShapeExtend_MsgRegistrator>());
    for (const auto& one : healed)
    {
      next->Bind(one.first, new TransferBRep_ShapeBinder(one.second));
    }
    return next;
  }

private:
  static TopoDS_Shape result(const Handle_<Transfer_Binder>& binder) { return binder.IsNull() ? TopoDS_Shape() : TransferBRep::ShapeResult(binder); }

  // Whether a product has any of the solids in it, however deep.
  bool holds_one(const TopoDS_Shape& shape)
  {
    if (myPlaces.count(shape.TShape().get()) != 0)
    {
      return true;
    }
    if (shape.ShapeType() != TopAbs_COMPOUND)
    {
      return false;
    }
    const auto known = myProducts.find(shape.TShape().get());
    if (known != myProducts.end())
    {
      return known->second;
    }
    bool holds = false;
    for (TopoDS_Iterator part(shape, false, false); part.More() && !holds; part.Next())
    {
      holds = holds_one(part.Value());
    }
    myProducts.emplace(shape.TShape().get(), holds);
    return holds;
  }

  Handle_<Transfer_TransientProcess>               myProcess;
  int                                              myRead     = 0;
  bool                                             mySeparate = true;
  Parts                                            myParts;
  std::vector<Patient>                             myPatients;
  std::vector<TopoDS_Shape>                        myShapes;
  std::unordered_map<const TopoDS_TShape*, size_t> myPlaces;
  std::unordered_map<const TopoDS_TShape*, bool>   myProducts;
  std::unordered_set<const Transfer_Binder*>       myWithin;
};

// The first pass and the healing, for a file that has been read and not yet
// transferred: the reader's own Transfer then does the rest. False when this
// file's solids cannot be healed apart; the reader is of no more use then.
inline bool read_ahead(STEPCAFControl_Reader& caf, const Handle_<TDocStd_Document>& document, const Report& report)
{
  STEPControl_Reader&                      reader    = caf.ChangeReader();
  const Handle_<StepData_StepModel>        model     = Handle_<StepData_StepModel>::DownCast(reader.Model());
  const int                                roots     = reader.NbRootsForTransfer();
  const Handle_<XSControl_TransferReader>& transfers = reader.WS()->TransferReader();
  if (model.IsNull() || transfers.IsNull() || transfers->TransientProcess().IsNull())
  {
    return false;
  }
  // As Transfer itself sets it, from the document.
  double unit = 1.0;
  XCAFDoc_DocumentTool::GetLengthUnit(document, unit, UnitsMethods_LengthUnit_Millimeter);
  model->SetLocalLengthUnit(unit);

  Postponed postponed(transfers->TransientProcess());
  // Which edges are smooth is marked on each root as it is done. That is for
  // the healed ones, in the second pass.
  const char* const smooth = "read.encoderegularity.angle";
  const double      angle  = Interface_Static::RVal(smooth);
  Interface_Static::SetRVal(smooth, 0.0);
  taker() = [&](const Handle_<ShapeProcess_ShapeContext>& context) { return postponed.take(context); };
  {
    const double          share    = 0.3;
    Handle_<Reporter>     reporter = new Reporter([&](double part) { report(part * share); });
    Message_ProgressScope scope(reporter->Start(), nullptr, std::max(roots, 1));
    for (int i = 1; i <= roots && postponed.separate(); ++i)
    {
      reader.TransferOneRoot(i, scope.Next());
    }
  }
  taker() = nullptr;
  Interface_Static::SetRVal(smooth, angle);
  if (!postponed.separate())
  {
    return false;
  }
  postponed.heal_all([&](double part) { report(0.3 + part * 0.7); });
  const Handle_<Transfer_TransientProcess> record = postponed.record();
  if (record.IsNull())
  {
    return false;
  }
  reader.ClearShapes();
  transfers->SetTransientProcess(record);
  return true;
}

} // namespace healing

#endif
